//! Stream adaptation, written once for every host: every 500 ms the session hands in what the
//! platform measured (capture, encode, send) and the viewer's reports; once a second this decides
//! the UDP pacing rate, the frame rate and bitrate, and the resolution step on a congested link.
//! Only a link that is clearly full is acted on at once (AdaptiveController::on_report).

pub mod controller;
pub mod pace;

pub use controller::{AdaptiveController, OneSecMetrics, RateChange};
pub use pace::PaceController;

use crate::stats::StageSummary;
use crate::telemetry::TelemetryDelta;
use crate::udp::BACKLOG_HOLD_US;

/// Resolution steps on a link that stays congested although the bitrate was already cut.
pub const CONGEST_SCALES: [f64; 3] = [1.0, 0.75, 0.5];

/// What the host measured over one 500 ms tick.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostInterval {
    pub cap_frames: u32,
    pub enc_frames: u32,
    pub enc_superseded: u32,
    pub enc_queue: StageSummary,
    pub encode: StageSummary,
    pub send_queue: StageSummary,
    pub send_errors: u32,
    pub tcp_active: bool,
    pub tcp_drops: u32,
    /// Region updates were what went out (`stream::RegionRates::active`).
    pub regions: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// New UDP pacing rate (Mbit/s).
    Pace { old: u32, new: u32 },
    /// New frame rate / bitrate targets (tell the viewer with T_STREAM_TARGETS).
    Rate(RateChange),
    /// New resolution step: index into CONGEST_SCALES.
    Congest { level: usize, reason: &'static str },
}

/// When the link stays congested although the bitrate was cut until the picture is starved of bits
/// (`AdaptiveController::starved_kbps`), lower the resolution one step; step back up after 30 s
/// without congestion (a bad second now and then only delays that). Clean seconds count on a still
/// screen too.
#[derive(Debug, Default)]
struct CongestLadder {
    level: usize,
    net_bad: std::collections::VecDeque<bool>,
    clean_secs: u32,
    hold_until_us: u64,
}

impl CongestLadder {
    /// `kbps`: the bitrate while `m` was measured (before `ctrl` changed it on that).
    fn tick(&mut self, m: &OneSecMetrics, ctrl: &AdaptiveController, kbps: u32, now_us: u64) -> Option<Action> {
        let active = m.enc_frames >= 10;
        // Only once the bitrate has nothing left to give. Above that the cuts do the work, and what
        // calls for them may be no slow link at all: after a burst of loss the pacing goes down to
        // 100 Mbit/s, where 4K pictures wait for each other on a clean link.
        let cut = kbps <= ctrl.starved_kbps() && kbps as u64 <= ctrl.initial_kbps() as u64 * 6 / 10;
        if active {
            self.net_bad.push_back(ctrl.last_net_bad() && cut);
            if self.net_bad.len() > 8 {
                self.net_bad.pop_front();
            }
        }
        if ctrl.last_net_bad() {
            self.clean_secs = self.clean_secs.saturating_sub(10);
        } else if active || m.client_fresh {
            self.clean_secs += 1;
        }
        if now_us < self.hold_until_us {
            return None;
        }
        let bad = self.net_bad.iter().filter(|b| **b).count();
        if active && bad >= 4 && self.level + 1 < CONGEST_SCALES.len() {
            self.level += 1;
            self.net_bad.clear();
            self.hold_until_us = now_us + 10_000_000;
            return Some(Action::Congest { level: self.level, reason: "congestion" });
        }
        if self.level > 0 && self.clean_secs >= 30 {
            self.level -= 1;
            self.clean_secs = 0;
            self.hold_until_us = now_us + 10_000_000;
            return Some(Action::Congest { level: self.level, reason: "recovered" });
        }
        None
    }
}

pub struct Adaptation {
    pub ctrl: AdaptiveController,
    pub pace: PaceController,
    congest: CongestLadder,
    telemetry: bool,
    accum: OneSecMetrics,
    enc_sum_us: u64,
    client_reports: usize,
    ticks: u64,
}

impl Adaptation {
    pub fn new(ctrl: AdaptiveController, pace: PaceController, telemetry: bool) -> Self {
        Adaptation {
            ctrl,
            pace,
            congest: CongestLadder::default(),
            telemetry,
            accum: OneSecMetrics::default(),
            enc_sum_us: 0,
            client_reports: 0,
            ticks: 0,
        }
    }

    pub fn congest_level(&self) -> usize {
        self.congest.level
    }

    /// Back to the full resolution: the session shows another display now.
    pub fn full_resolution(&mut self) {
        self.congest = CongestLadder::default();
    }

    /// One 500 ms tick. `hidden`: the viewer's window is minimized (no resolution steps then).
    pub fn tick(&mut self, h: &HostInterval, deltas: &[TelemetryDelta], last_rx_us: u64, hidden: bool, now_us: u64) -> Vec<Action> {
        let a = &mut self.accum;
        a.cap_frames += h.cap_frames;
        a.enc_frames += h.enc_frames;
        a.enc_superseded += h.enc_superseded;
        a.enc_queue_p95_us = a.enc_queue_p95_us.max(h.enc_queue.p95_us);
        self.enc_sum_us = self.enc_sum_us.wrapping_add(h.encode.sum_us);
        a.encode_p95_us = a.encode_p95_us.max(h.encode.p95_us);
        // Region updates go on while up to BACKLOG_HOLD_US waits to be sent and hold new captures
        // beyond: waiting that long is how they keep to a slow link (fewer pictures), and a lower
        // bitrate does nothing for them (their pictures are encoded at a fixed quality). Only a
        // wait beyond it is congestion. Whole pictures do get smaller: every wait counts for them.
        let queue = if h.regions { h.send_queue.p95_us.saturating_sub(BACKLOG_HOLD_US) } else { h.send_queue.p95_us };
        a.send_queue_p95_us = a.send_queue_p95_us.max(queue);
        a.send_errors += h.send_errors;
        a.tcp_active |= h.tcp_active;
        a.tcp_drops += h.tcp_drops;
        self.client_reports += deltas.len();
        for d in deltas {
            let r = &d.raw;
            if r.rtt_min_us > 0 {
                let v = r.rtt_min_us as u64;
                a.rtt_min_us = if a.rtt_min_us == 0 { v } else { a.rtt_min_us.min(v) };
            }
            a.rtt_p95_us = a.rtt_p95_us.max(r.rtt_p95_us as u64);
            a.queue_p95_us = a.queue_p95_us.max(r.queue_p95_us as u64);
            a.decode_p95_us = a.decode_p95_us.max(r.decode_p95_us as u64);
            a.drops_net = a.drops_net.wrapping_add(d.drops_net);
            a.drops_decode = a.drops_decode.wrapping_add(d.drops_decode);
            a.pkts_expected = a.pkts_expected.wrapping_add(d.pkts_expected);
            a.pkts_missing_orig = a.pkts_missing_orig.wrapping_add(d.pkts_missing_orig);
            a.pkts_expected_big = a.pkts_expected_big.wrapping_add(d.pkts_expected_big);
            a.pkts_missing_big = a.pkts_missing_big.wrapping_add(d.pkts_missing_big);
            a.decode_queue_max = a.decode_queue_max.max(r.decode_queue_max);
        }
        let mut out = Vec::new();
        if self.telemetry {
            for d in deltas {
                let r = self.ctrl.on_report(d.raw.rtt_min_us as u64, d.pkts_expected, d.pkts_missing_orig, now_us);
                out.extend(r.map(Action::Rate));
            }
        }
        self.ticks += 1;
        if self.ticks % 2 != 0 {
            return out;
        }

        // Once a second.
        let rx_age = now_us.saturating_sub(last_rx_us);
        let mut m = std::mem::take(&mut self.accum);
        m.client_fresh = self.telemetry && self.client_reports > 0 && last_rx_us > 0 && rx_age <= 2_000_000;
        m.encode_avg_us = if m.enc_frames > 0 { self.enc_sum_us / m.enc_frames as u64 } else { 0 };
        self.enc_sum_us = 0;
        self.client_reports = 0;

        if !m.tcp_active {
            // Pacing first: loss on large frames usually means a slower hop dropping line-rate
            // bursts, which a gentler send rate fixes without lowering the picture quality.
            let old = self.pace.mbps();
            if let Some(new) =
                self.pace.tick(m.pkts_expected, m.pkts_missing_orig, m.pkts_expected_big, m.pkts_missing_big, m.client_fresh, now_us)
            {
                out.push(Action::Pace { old, new });
            }
            m.pace_at_floor = self.pace.bitrate_may_cut(now_us);
        }
        let kbps = self.ctrl.kbps();
        if let Some(c) = self.ctrl.tick(&m, now_us) {
            out.push(Action::Rate(c));
        }
        if !hidden {
            if let Some(c) = self.congest.tick(&m, &self.ctrl, kbps, now_us) {
                out.push(c);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::ClientTelemetry;

    fn delta(rtt_min: u32) -> TelemetryDelta {
        TelemetryDelta {
            raw: ClientTelemetry { rtt_min_us: rtt_min, rtt_p95_us: rtt_min + 1000, ..Default::default() },
            pkts_expected: 2_000,
            ..Default::default()
        }
    }

    #[test]
    fn a_full_link_is_acted_on_between_the_evaluations() {
        let ctrl = AdaptiveController::new(1920, 1080, 60, 60, 100_000, 0);
        let mut a = Adaptation::new(ctrl, PaceController::default(), true);
        let host = HostInterval { cap_frames: 30, enc_frames: 30, ..Default::default() };
        let mut tick = |t: u64, rtt| a.tick(&host, &[delta(rtt)], t, false, t);
        assert!(tick(500_000, 2_000).is_empty());
        assert!(tick(1_000_000, 2_000).is_empty());
        let acts = tick(1_500_000, 80_000);
        assert!(matches!(acts[..], [Action::Rate(RateChange { new_kbps: 70_000, .. })]), "{acts:?}");
    }

    #[test]
    fn evaluates_once_a_second_and_steps_resolution_down() {
        let ctrl = AdaptiveController::new(1920, 1080, 60, 60, 100_000, 0);
        let mut a = Adaptation::new(ctrl, PaceController::default(), true);
        let host = HostInterval { cap_frames: 30, enc_frames: 30, ..Default::default() };
        let mut t = 5_000_000u64;
        let mut congest = None;
        let mut rates = 0;
        for i in 0..160 {
            t += 500_000;
            let rtt = if i < 2 { 2_000 } else { 40_000 };
            let acts = a.tick(&host, &[delta(rtt)], t, false, t);
            if i % 2 == 0 {
                assert!(acts.is_empty());
            }
            for act in acts {
                match act {
                    Action::Rate(_) => rates += 1,
                    Action::Congest { level, .. } => congest = congest.or(Some((level, a.ctrl.kbps()))),
                    Action::Pace { .. } => {}
                }
            }
        }
        assert!(rates >= 2);
        let (level, kbps) = congest.expect("resolution step");
        assert_eq!(level, 1);
        assert!(kbps <= a.ctrl.starved_kbps(), "{kbps}");
    }

    /// A session on a link that carries it easily, but loses the tails of big pictures from 30 s
    /// for 12 s (which turns the pacing down to 100 Mbit/s) and then for a second every `again` s:
    /// seconds at a lower resolution.
    fn over_bursty_link((w, h): (u32, u32), ask: u32, fps: u32, again: u64) -> usize {
        let mut a = Adaptation::new(AdaptiveController::new(w, h, fps, fps, ask, 0), PaceController::default(), true);
        let mut rng = 0x2545_F491_4F6C_DD1Du64;
        let mut rand = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut t, mut free, mut low) = (0f64, 0f64, 0);
        for tick in 1..=1800u64 {
            let now = tick * 500_000;
            let (mut waits, mut all, mut big) = (Vec::new(), 0, 0);
            while t < now as f64 {
                let mean = a.ctrl.kbps() as f64 * CONGEST_SCALES[a.congest_level()] * 125.0 / a.ctrl.fps() as f64;
                // Small changes mostly, now and then much of the picture.
                let size: f64 = if rand() < 0.12 { mean * (2.0 + 4.0 * rand()) } else { mean * 1.2 * rand() };
                let packets = (size / 1376.0).ceil() as u32;
                all += packets;
                big += if packets > uulan_core::proto::BIG_FRAME_PKTS as u32 { packets } else { 0 };
                let start = free.max(t);
                waits.push((start - t) as u64);
                free = start + size * 8.0 / a.pace.mbps() as f64;
                t += 1e6 / a.ctrl.fps() as f64;
            }
            waits.sort_unstable();
            let sec = now / 1_000_000;
            let lost = if (30..42).contains(&sec) || (sec > 60 && sec % again == 0) { big / 15 } else { 0 };
            let d = TelemetryDelta {
                raw: ClientTelemetry { rtt_min_us: 2_500, rtt_p95_us: 4_000, ..Default::default() },
                pkts_expected: all,
                pkts_missing_orig: lost,
                pkts_expected_big: big,
                pkts_missing_big: lost,
                ..Default::default()
            };
            let host = HostInterval {
                cap_frames: waits.len() as u32,
                enc_frames: waits.len() as u32,
                send_queue: StageSummary { p95_us: waits[(waits.len() * 95 / 100).min(waits.len() - 1)], ..Default::default() },
                ..Default::default()
            };
            a.tick(&host, &[d], now, false, now);
            low += (tick % 2 == 0 && a.congest_level() > 0) as usize;
        }
        low
    }

    #[test]
    fn slow_pacing_on_a_clean_link_keeps_the_resolution() {
        // "Ultra" at 60 and 120 fps, and 1080p90 at 80 Mbit/s, 15 minutes (before: 30 to 250 s of
        // them at 0.75 or 0.5).
        for (size, ask, fps) in [((3840, 2160), 74_649, 60), ((3840, 2160), 149_299, 120), ((1920, 1080), 80_000, 90)] {
            for again in [20, 40, 10_000] {
                assert_eq!(over_bursty_link(size, ask, fps, again), 0, "{size:?}, {ask} kbit/s at {fps} fps, again every {again} s");
            }
        }
    }

    #[test]
    fn a_starved_resolution_comes_back_although_a_second_is_bad_now_and_then() {
        // 4K60 over 5 Mbit/s for a minute, then a fast link with a bad second every 20 s.
        let s = through_queue(3840, 2160, 60, 74_649, |t| {
            let s = t / 1_000_000;
            if (30..90).contains(&s) || (s > 90 && s % 20 == 0) { 5_000 } else { 500_000 }
        }, 400);
        assert!(s.iter().any(|r| r.2 == 2), "{s:?}");
        let last = s.iter().rev().find(|r| r.2 > 0).unwrap().0;
        assert!(last < 250, "lower resolution until {last} s");
    }

    #[test]
    fn region_updates_waiting_for_a_slow_link_are_no_congestion() {
        // 4K at 144 fps over a link that carries less than it asks for: region updates go on while up
        // to BACKLOG_HOLD_US waits (20 ms here), whole pictures make that wait too. Only theirs
        // turns the bitrate down; region updates' only beyond the hold.
        let run = |regions: bool, wait_us: u64| {
            let ctrl = AdaptiveController::new(3840, 2160, 144, 144, 179_159, 0);
            let mut a = Adaptation::new(ctrl, PaceController::default(), true);
            let host = HostInterval {
                cap_frames: 60,
                enc_frames: 60,
                send_queue: StageSummary { count: 60, p95_us: wait_us, max_us: wait_us, ..Default::default() },
                regions,
                ..Default::default()
            };
            let mut acts = Vec::new();
            let mut t = 0;
            for _ in 0..60 {
                t += 500_000;
                acts.extend(a.tick(&host, &[delta(2_000)], t, false, t));
            }
            (acts.len(), a.ctrl.kbps(), a.congest_level())
        };
        assert_eq!(run(true, 20_000), (0, 179_159, 0));
        let (changes, kbps, _) = run(false, 20_000);
        assert!(changes > 0 && kbps < 120_000, "{changes} {kbps}");
        let (changes, kbps, _) = run(true, 40_000);
        assert!(changes > 0 && kbps < 120_000, "{changes} {kbps}");
    }

    /// A 4K@144 session asking for `ask` over a link that carries `link` kbit/s, busy for 3 minutes:
    /// seconds congested (in all, and after the first 30), seconds at a lower resolution, and the
    /// bitrate at the end.
    fn over_link(ask: u32, link: u32) -> (u32, u32, u32, u32) {
        let mut c = AdaptiveController::new(3840, 2160, 144, 144, ask, 0);
        c.on_report(2_000, 0, 0, 0);
        let mut g = CongestLadder::default();
        let (mut congested, mut late, mut low) = (0, 0, 0);
        for s in 1..=180u64 {
            let now = s * 1_000_000;
            // A lower resolution takes less (`effective_kbps`).
            let bad = c.kbps() as f64 * CONGEST_SCALES[g.level] > link as f64;
            let m = OneSecMetrics {
                cap_frames: c.fps(),
                enc_frames: c.fps(),
                client_fresh: true,
                rtt_min_us: if bad { 32_000 } else { 2_000 },
                rtt_p95_us: if bad { 40_000 } else { 3_000 },
                encode_avg_us: 2_000,
                encode_p95_us: 3_000,
                pkts_expected: 5_000,
                ..Default::default()
            };
            congested += bad as u32;
            late += (bad && s > 30) as u32;
            low += (g.level > 0) as u32;
            let kbps = c.kbps();
            c.tick(&m, now);
            g.tick(&m, &c, kbps, now);
        }
        (congested, late, low, c.kbps())
    }

    #[test]
    fn a_session_asking_for_more_than_the_link_carries_settles_below_it() {
        // 4K at 144 fps, "ultra": 179 Mbit/s. Congested at the start for a few seconds, then for a
        // second where a step back up is tried (30 s apart at first, then 1 and 2 minutes); no lower
        // resolution: the cuts on the way down from the start are no sign of one.
        for link in [100_000, 150_000] {
            let (congested, late, low, kbps) = over_link(179_159, link);
            assert!(congested <= 12 && late <= 3, "link {link}: congested {congested} s, {late} after 30 s");
            assert_eq!(low, 0, "link {link}");
            assert!(kbps <= link && kbps >= link * 3 / 4, "link {link}: {kbps} kbit/s");
        }
        // Where the link carries it, at once.
        assert_eq!(over_link(179_159, 250_000), (0, 0, 0, 179_159));
    }
    /// A session asking for `ask` kbit/s through a hop that carries `link(t)` and queues up to
    /// 250 ms (what a full Wi-Fi link showed), stepped every 50 ms, the viewer reporting every
    /// 500 ms: per second the bitrate, the resolution step, the smallest queue (ms) and the loss.
    fn through_queue(w: u32, h: u32, fps: u32, ask: u32, link: impl Fn(u64) -> u32, secs: u64) -> Vec<(u64, u32, usize, f64, f64)> {
        let mut a = Adaptation::new(AdaptiveController::new(w, h, fps, fps, ask, 0), PaceController::default(), true);
        let (mut backlog, mut sent, mut lost, mut qmin, mut qmax) = (0f64, 0f64, 0f64, f64::MAX, 0f64);
        let mut seconds = Vec::new();
        for step in 1..=secs * 20 {
            let now = step * 50_000;
            let l = link(now) as f64;
            let send = a.ctrl.kbps() as f64 * CONGEST_SCALES[a.congest_level()];
            backlog = (backlog + (send - l) * 0.05).max(0.0);
            sent += send * 0.05;
            if backlog > l * 0.25 {
                lost += backlog - l * 0.25;
                backlog = l * 0.25;
            }
            qmin = qmin.min(backlog / l * 1000.0);
            qmax = qmax.max(backlog / l * 1000.0);
            if step % 10 != 0 {
                continue;
            }
            let d = TelemetryDelta {
                raw: ClientTelemetry { rtt_min_us: 2_000 + (qmin * 1000.0) as u32, rtt_p95_us: 3_000 + (qmax * 1000.0) as u32, ..Default::default() },
                pkts_expected: (sent / 9.6) as u32,
                pkts_missing_orig: (lost / 9.6) as u32,
                ..Default::default()
            };
            let host = HostInterval { cap_frames: a.ctrl.fps() / 2, enc_frames: a.ctrl.fps() / 2, ..Default::default() };
            a.tick(&host, &[d], now, false, now);
            if step % 20 == 0 {
                seconds.push((now / 1_000_000, a.ctrl.kbps(), a.congest_level(), qmin, lost / sent.max(1.0)));
            }
            (sent, lost, qmin, qmax) = (0.0, 0.0, f64::MAX, 0.0);
        }
        seconds
    }

    #[test]
    fn a_link_slower_than_the_stream_is_cut_within_seconds() {
        let congested = |s: &[(u64, u32, usize, f64, f64)], from: u64, to: u64| {
            s.iter().filter(|r| r.0 > from && r.0 <= to && (r.3 > 10.0 || r.4 > 0.01)).count()
        };
        // 4K at 144 fps, "ultra": 179 Mbit/s. Cut 30 % a report until it drains (one 1 s window
        // cutting 20 % every other second took 6–14 s here, and the 60 Mbit/s link lowered the
        // resolution for two minutes); later only the seconds a step back up is tried.
        for link in [150_000, 100_000, 60_000] {
            let s = through_queue(3840, 2160, 144, 179_159, |_| link, 180);
            let kbps = s.last().unwrap().1;
            assert!(congested(&s, 0, 10) <= 4 && congested(&s, 0, 180) <= 10, "link {link}: {s:?}");
            assert!(s.iter().all(|r| r.2 == 0), "link {link}: lower resolution");
            assert!(kbps <= link && kbps >= link * 3 / 4, "link {link}: {kbps} kbit/s");
        }
        let s = through_queue(3840, 2160, 144, 179_159, |_| 250_000, 60);
        assert!(congested(&s, 0, 60) == 0 && s.last().unwrap().1 == 179_159);
        // 1080p60 at 33 Mbit/s, the link drops to 20 Mbit/s after 20 s: 2 s congested (9 before).
        let s = through_queue(1920, 1080, 60, 33_000, |t| if t < 20_000_000 { 1_000_000 } else { 20_000 }, 60);
        assert!(congested(&s, 20, 32) <= 2, "{s:?}");
    }
}
