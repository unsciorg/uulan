//! Non-oscillating 1 Hz adaptive frame-rate and bitrate controller: network-bound cuts the
//! bitrate, encode- or decode-bound drops a frame-rate rung, and a clean link probes one lever
//! at a time (3 s, rolled back with exponential backoff if it goes bad). A link that is clearly
//! full doesn't wait for that: `on_report` cuts the bitrate on the viewer's 500 ms reports.

use uulan_core::proto::{REASON_DECODE, REASON_ENCODE, REASON_NETWORK, REASON_PROBE, REASON_ROLLBACK};

/// Aggregated 1-second metrics.
#[derive(Clone, Copy, Debug, Default)]
pub struct OneSecMetrics {
    // Host side (always available).
    pub cap_frames: u32,
    pub enc_frames: u32,
    pub enc_superseded: u32,
    pub enc_queue_p95_us: u64,
    pub encode_avg_us: u64,
    pub encode_p95_us: u64,
    pub send_queue_p95_us: u64,
    pub send_errors: u32,
    pub tcp_active: bool,
    pub tcp_drops: u32,

    // Viewer side (valid only when `client_fresh`).
    pub client_fresh: bool,
    pub rtt_min_us: u64,
    pub rtt_p95_us: u64,
    pub queue_p95_us: u64,
    pub decode_p95_us: u64,
    pub drops_net: u32,
    pub drops_decode: u32,
    pub pkts_expected: u32,
    pub pkts_missing_orig: u32,
    pub pkts_expected_big: u32,
    pub pkts_missing_big: u32,
    pub decode_queue_max: u16,
    /// The pace controller can't slow the send rate any further, so viewer loss now means the
    /// bitrate itself is too high for the link.
    pub pace_at_floor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateChange {
    pub old_fps: u32,
    pub old_kbps: u32,
    pub new_fps: u32,
    pub new_kbps: u32,
    pub net_cap_kbps: u32,
    pub reason: u8,
    pub revision: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lever {
    Bitrate,
    Fps,
}

#[derive(Clone, Copy, Debug)]
struct Probe {
    lever: Lever,
    pre_rung: usize,
    pre_net_cap: u32,
    remaining: i32,
}

/// Queueing delay above the base RTT that a link only has when it can't carry the bitrate.
const LONG_QUEUE_US: u64 = 40_000;
/// Loss that means a queue of any length is overflowing.
const OVERFLOW_LOSS: f64 = 0.2;
/// A cut takes two reports to show up (a little less: they don't come exactly 500 ms apart).
const FAST_CUT_HOLD_US: u64 = 900_000;

const BASE_LADDER: [u32; 9] = [30, 40, 48, 60, 72, 90, 100, 120, 144];

#[derive(Debug)]
pub struct AdaptiveController {
    ladder: Vec<u32>,
    ceiling_fps: u32,
    ceiling_kbps: u32,
    floor_kbps: u32,
    starved_kbps: u32,

    rung: usize,
    fps: u32,
    net_cap_kbps: u32,
    kbps: u32,
    revision: u32,

    baseline_rtt_us: u64,
    /// Queueing delay in the viewer's last report.
    last_queue_us: u64,
    fast_hold_until_us: u64,
    bad_net: u32,
    bad_encode: u32,
    bad_decode: u32,
    clean: u32,

    settle_until_us: u64,
    increase_hold_until_us: u64,

    probe: Option<Probe>,
    bitrate_backoff_s: u64,
    fps_backoff_s: u64,
    bitrate_suppress_until_us: u64,
    fps_suppress_until_us: u64,
    last_net_bad: bool,
    initial_kbps: u32,
    start_net_cap_kbps: u32,
    net_clean_secs: u32,
}

fn coupled(target_fps: u32, ceiling_fps: u32, net_cap: u32, ceiling_kbps: u32, floor_kbps: u32) -> u32 {
    let scaled = (ceiling_kbps as u64 * target_fps as u64 / ceiling_fps.max(1) as u64) as u32;
    net_cap.min(scaled).min(ceiling_kbps).max(floor_kbps)
}

impl AdaptiveController {
    /// `width`×`height`: the session's stream size; `req_fps`: what the viewer asked for;
    /// `negotiated_*`: the ceilings after the host's limits.
    pub fn new(width: u32, height: u32, req_fps: u32, negotiated_fps: u32, negotiated_kbps: u32, now_us: u64) -> Self {
        let ceiling_fps = negotiated_fps.max(10);
        let ceiling_kbps = negotiated_kbps.max(2_000);
        let is_4k = width as u64 * height as u64 > 2560 * 1600;
        let floor_kbps = if is_4k && ceiling_kbps >= 8_000 { 8_000 } else { ceiling_kbps.min(2_000) };

        let low = req_fps.clamp(10, 30);
        let high = ceiling_fps;
        let mut ladder: Vec<u32> = BASE_LADDER.iter().copied().filter(|&f| f >= low && f <= high).collect();
        if !ladder.contains(&low) {
            ladder.push(low);
        }
        if !ladder.contains(&high) {
            ladder.push(high);
        }
        ladder.sort_unstable();
        ladder.dedup();

        // Start at the top rung. If this machine's encoder can't keep up at this resolution, the
        // encode-bound rule drops straight to the rate it managed within a few seconds.
        let rung = ladder.len() - 1;
        let fps = ladder[rung];
        // At what the viewer asked for, 4K too: a fixed start below it is a guess at the link, and
        // probing up from there took minutes (5 % a step). Where the link carries less, the network
        // rule cuts it.
        let net_cap_kbps = ceiling_kbps;
        let kbps = coupled(fps, ceiling_fps, net_cap_kbps, ceiling_kbps, floor_kbps);
        AdaptiveController {
            ladder,
            ceiling_fps,
            ceiling_kbps,
            floor_kbps,
            starved_kbps: (width as u64 * height as u64 * 3 / 2000) as u32,
            rung,
            fps,
            net_cap_kbps,
            kbps,
            revision: 1,
            baseline_rtt_us: 0,
            last_queue_us: 0,
            fast_hold_until_us: 0,
            bad_net: 0,
            bad_encode: 0,
            bad_decode: 0,
            clean: 0,
            // Hardware encoders take a second or two to clock up after a cold start: the first
            // seconds would otherwise read as encode-bound.
            settle_until_us: now_us + 4_000_000,
            increase_hold_until_us: now_us + 8_000_000,
            probe: None,
            bitrate_backoff_s: 30,
            fps_backoff_s: 30,
            bitrate_suppress_until_us: 0,
            fps_suppress_until_us: 0,
            last_net_bad: false,
            initial_kbps: kbps,
            start_net_cap_kbps: net_cap_kbps,
            net_clean_secs: 0,
        }
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }
    pub fn kbps(&self) -> u32 {
        self.kbps
    }
    pub fn revision(&self) -> u32 {
        self.revision
    }
    pub fn net_cap_kbps(&self) -> u32 {
        self.net_cap_kbps
    }
    /// Bitrate the session started with (the resolution step-down compares against it).
    pub fn initial_kbps(&self) -> u32 {
        self.initial_kbps
    }
    /// Below this a picture of the session's size gets too few bits, and a smaller one looks better:
    /// 12 Mbit/s at 4K, 5.5 at 1440p, 3 at 1080p.
    pub fn starved_kbps(&self) -> u32 {
        self.starved_kbps
    }
    /// The last evaluated window looked network-congested (loss or queueing delay).
    pub fn last_net_bad(&self) -> bool {
        self.last_net_bad
    }

    /// Caps the bitrate when switching video to TCP so WAN links start gently (e.g. 30 Mbps)
    /// and ramp up cleanly from there.
    pub fn clamp_for_tcp(&mut self, cap_kbps: u32, now_us: u64) -> Option<RateChange> {
        let cap = cap_kbps.clamp(self.floor_kbps, self.ceiling_kbps);
        self.start_net_cap_kbps = self.start_net_cap_kbps.min(cap);
        if self.net_cap_kbps <= cap && self.kbps <= cap {
            return None;
        }
        self.probe = None;
        self.reset_streaks();
        self.apply(self.rung, cap, uulan_core::proto::REASON_INIT, now_us, false)
    }

    /// One viewer report (every ~500 ms), before the window it belongs to is evaluated. A queue
    /// that is long or overflowing holds the picture back by its whole length, and loses
    /// keyframes once it is full: the bitrate is cut at once, also during a settle time, and again
    /// every second until the queue drains.
    pub fn on_report(&mut self, rtt_min_us: u64, expected: u32, missing: u32, now_us: u64) -> Option<RateChange> {
        if rtt_min_us > 0 && (self.baseline_rtt_us == 0 || rtt_min_us < self.baseline_rtt_us) {
            self.baseline_rtt_us = rtt_min_us;
        }
        let base = self.baseline_rtt_us;
        if base == 0 {
            return None;
        }
        let loss = if expected >= 200 { missing.min(expected) as f64 / expected as f64 } else { 0.0 };
        // No round trip at all in the report: the pings were lost with the video.
        let queue = if rtt_min_us > 0 { rtt_min_us.saturating_sub(base) } else { self.last_queue_us };
        let last = std::mem::replace(&mut self.last_queue_us, queue);
        let overflowing = loss > OVERFLOW_LOSS && (rtt_min_us == 0 || queue > base.max(10_000));
        let long = rtt_min_us > 0 && queue > base.max(LONG_QUEUE_US);
        if !long && !overflowing {
            return None;
        }
        self.net_clean_secs = 0;
        // Shrinking already: the last cut was enough, the rest only has to drain. A few ms less
        // is no sign of that in a short queue.
        let draining = last.saturating_sub(queue) > (last * 15 / 100).max(10_000);
        if now_us < self.fast_hold_until_us || draining {
            return None;
        }
        self.fast_hold_until_us = now_us + FAST_CUT_HOLD_US;
        if let Some(p) = self.probe.take() {
            return self.rollback(p, now_us);
        }
        let cap = self.net_cap_kbps.min(self.kbps) * 70 / 100;
        self.reset_streaks();
        self.apply(self.rung, cap, REASON_NETWORK, now_us, false)
    }

    /// Evaluates one 1-second window. Returns a change if (fps, kbps) changed.
    pub fn tick(&mut self, m: &OneSecMetrics, now_us: u64) -> Option<RateChange> {
        if m.client_fresh && m.rtt_min_us > 0 {
            if self.baseline_rtt_us == 0 || m.rtt_min_us < self.baseline_rtt_us {
                self.baseline_rtt_us = m.rtt_min_us;
            } else {
                let threshold = (self.baseline_rtt_us / 2).max(15_000);
                if m.rtt_min_us.saturating_sub(self.baseline_rtt_us) <= threshold {
                    // Slow upward drift tracking (5 %) only when not in a standing queue.
                    self.baseline_rtt_us = (self.baseline_rtt_us * 19 + m.rtt_min_us) / 20;
                }
            }
        }
        let base = self.baseline_rtt_us;
        let active = m.enc_frames >= 10;
        let frame_us = 1_000_000 / self.fps.max(1) as u64;
        let loss_rate = if m.pkts_expected > 0 { m.pkts_missing_orig as f64 / m.pkts_expected as f64 } else { 0.0 };

        // 1. Network-bound: the local send queue and send errors always; viewer loss when fresh.
        let local_net_bad = if m.tcp_active {
            m.send_queue_p95_us > 25_000 || m.tcp_drops > 0 || m.send_errors >= 3
        } else {
            m.send_queue_p95_us > 5_000 || m.send_errors >= 3
        };
        let rtt_threshold = base + (base / 2).max(2_000);
        // Viewer loss cuts the bitrate only once pacing is at its floor: until then the pace
        // controller handles it (bursts, not the average rate, are what a slow hop drops).
        // When video runs over TCP, UDP telemetry has no video packets so ignore UDP loss_bad.
        let loss_bad = !m.tcp_active
            && m.client_fresh
            && m.pace_at_floor
            && ((m.pkts_expected >= 200 && loss_rate > 0.01 && m.rtt_p95_us > rtt_threshold) || m.drops_net > 0);
        // Delay-based (Wi-Fi / WAN): access-point or bottleneck queues fill before packets drop.
        // Judge strictly by queueing delay above baseline RTT (works for both 1 ms LANs and
        // ~50 ms cross-ISP WAN links without treating a 50 ms baseline as permanent congestion).
        let queue_us = m.rtt_min_us.saturating_sub(base);
        let delay_bad =
            m.client_fresh && m.rtt_min_us > 0 && base > 0 && queue_us > (base / 2).max(15_000);
        let client_net_bad = loss_bad || delay_bad;
        self.last_net_bad = client_net_bad || local_net_bad;
        let net_bad = local_net_bad || client_net_bad;
        if net_bad || (m.client_fresh && loss_rate >= 0.01) {
            self.net_clean_secs = 0;
        } else if m.client_fresh {
            self.net_clean_secs += 1;
        }

        // 2. Encode-bound: genuine drops (> 5 % and at least 4 frames superseded), or a sustained
        // queue stall together with deep in-flight residence (two frames in flight read as ~2x the
        // interval normally).
        let superseded = if m.cap_frames >= 10 { m.enc_superseded as f64 / m.cap_frames as f64 } else { 0.0 };
        let drop_bad = m.enc_superseded >= 4 && superseded > 0.05;
        let enc_bad = drop_bad
            || (m.enc_queue_p95_us > frame_us.max(10_000) && m.encode_p95_us > frame_us * 180 / 100);

        // 3. Decode-bound (viewer side, only when fresh).
        let dec_bad = m.client_fresh
            && ((m.queue_p95_us > frame_us * 50 / 100 && m.decode_p95_us > frame_us * 80 / 100)
                || (m.drops_decode > 0 && (m.decode_p95_us > frame_us * 65 / 100 || m.decode_queue_max > 3)));

        // An active probe is observed for 3 s.
        if let Some(mut p) = self.probe {
            if !m.client_fresh {
                self.probe = None;
                return self.rollback(p, now_us);
            }
            if !active {
                return None;
            }
            if net_bad || enc_bad || dec_bad {
                self.probe = None;
                return self.rollback(p, now_us);
            }
            p.remaining -= 1;
            if p.remaining <= 0 {
                match p.lever {
                    Lever::Bitrate => self.bitrate_backoff_s = 30,
                    Lever::Fps => self.fps_backoff_s = 30,
                }
                self.probe = None;
                self.increase_hold_until_us = now_us + 8_000_000;
                self.clean = 0;
            } else {
                self.probe = Some(p);
            }
            return None;
        }

        // Nothing changed since the start: that settle time is for the encoder's clock, the link is
        // judged even so (a session that asks for more than it carries would wait 4 s congested).
        let starting = self.revision == 1;
        if now_us < self.settle_until_us && !(starting && net_bad) {
            self.reset_streaks();
            return None;
        }

        // After a network cut, once the link has been clean for 10 s go back toward the starting
        // cap, busy or not: probes need a busy window, which a desktop seldom has. Each step is
        // watched as a probe, though: where the link can't carry it (the session asked for more
        // than it has), it goes back at the first bad window and is tried again only after a
        // backoff, instead of a congested second or two every 13 s.
        if self.net_cap_kbps < self.start_net_cap_kbps
            && self.net_clean_secs >= 10
            && now_us >= self.increase_hold_until_us
            && now_us >= self.bitrate_suppress_until_us
        {
            self.net_clean_secs = 0;
            self.reset_streaks();
            let cap = self.start_net_cap_kbps.min((self.net_cap_kbps + 2_000).max(self.net_cap_kbps * 125 / 100));
            self.probe = Some(Probe { lever: Lever::Bitrate, pre_rung: self.rung, pre_net_cap: self.net_cap_kbps, remaining: 3 });
            return self.apply(self.rung, cap, REASON_PROBE, now_us, true);
        }

        if !active {
            return None;
        }

        self.bad_net = if net_bad { self.bad_net + 1 } else { 0 };
        self.bad_encode = if enc_bad { self.bad_encode + 1 } else { 0 };
        self.bad_decode = if dec_bad { self.bad_decode + 1 } else { 0 };

        // Priority 1: network-bound cuts the bitrate 20 %.
        if self.bad_net >= 2 {
            let cap = (self.net_cap_kbps.min(self.kbps) * 80 / 100).max(self.floor_kbps);
            self.reset_streaks();
            if cap < self.net_cap_kbps {
                return self.apply(self.rung, cap, REASON_NETWORK, now_us, false);
            }
            return None;
        }

        // Priority 2: encode-bound drops the frame rate; when the encoder drops frames across a
        // representative window, straight to the highest rung at or below the rate it managed
        // while captures were actually arriving (an intermittent burst offers fewer frames than
        // `self.fps` even when the encoder runs much faster than `m.enc_frames`).
        if self.bad_encode >= 2 {
            self.reset_streaks();
            if self.rung == 0 {
                return None;
            }
            let mut target = self.rung - 1;
            if drop_bad && m.cap_frames >= self.fps / 3 {
                let offered = m.cap_frames.min(self.fps).max(1);
                let managed = (m.enc_frames as u64 * self.fps as u64 / offered as u64) as u32;
                if let Some(fit) = self.ladder.iter().rposition(|&f| f <= managed) {
                    target = target.min(fit);
                }
            }
            return self.apply(target, self.net_cap_kbps, REASON_ENCODE, now_us, false);
        }

        // Priority 3: decode-bound drops one rung.
        if self.bad_decode >= 2 {
            self.reset_streaks();
            if self.rung > 0 {
                return self.apply(self.rung - 1, self.net_cap_kbps, REASON_DECODE, now_us, false);
            }
            return None;
        }

        // Recovery needs fresh telemetry and an expired hold-down.
        if !m.client_fresh || now_us < self.increase_hold_until_us {
            self.clean = 0;
            return None;
        }

        let full_busy = m.enc_frames as f64 >= self.fps as f64 * 0.75;
        let burst_kept_up = m.cap_frames >= 15
            && m.enc_frames * 20 >= m.cap_frames * 19
            && (m.encode_p95_us == 0 || m.encode_p95_us < frame_us * 120 / 100);
        let healthy = !net_bad
            && !enc_bad
            && !dec_bad
            && m.enc_queue_p95_us < 7_000
            && superseded < 0.01
            && m.decode_p95_us < frame_us * 70 / 100
            && m.queue_p95_us < frame_us * 25 / 100
            && m.drops_net == 0
            && m.drops_decode == 0
            && loss_rate < 0.002;
        if !healthy {
            self.clean = 0;
            return None;
        }
        if full_busy || (self.rung + 1 < self.ladder.len() && burst_kept_up) {
            self.clean += 1;
        } else if m.cap_frames > 0 && m.enc_frames * 20 < m.cap_frames * 19 {
            self.clean = 0;
        }
        if self.clean < 6 {
            return None;
        }

        // One lever at a time: frame rate first while the bitrate is already comfortable, so
        // bitrate probing can't starve frame-rate recovery.
        if self.kbps >= 40_000 {
            if let Some(r) = self.try_probe_fps(m, superseded, now_us) {
                return Some(r);
            }
        }
        if full_busy && self.net_cap_kbps < self.ceiling_kbps && now_us >= self.bitrate_suppress_until_us {
            let step = (self.net_cap_kbps * 5 / 100).clamp(500, 5_000);
            let cand_cap = self.ceiling_kbps.min(self.net_cap_kbps + step);
            let cand = coupled(self.fps, self.ceiling_fps, cand_cap, self.ceiling_kbps, self.floor_kbps);
            if cand_cap > self.net_cap_kbps && cand > self.kbps {
                self.probe = Some(Probe { lever: Lever::Bitrate, pre_rung: self.rung, pre_net_cap: self.net_cap_kbps, remaining: 3 });
                self.clean = 0;
                return self.apply(self.rung, cand_cap, REASON_PROBE, now_us, true);
            }
        }
        if self.kbps < 40_000 {
            return self.try_probe_fps(m, superseded, now_us);
        }
        None
    }

    fn try_probe_fps(&mut self, m: &OneSecMetrics, superseded: f64, now_us: u64) -> Option<RateChange> {
        if self.rung + 1 >= self.ladder.len() || now_us < self.fps_suppress_until_us {
            return None;
        }
        let next_us = 1_000_000 / self.ladder[self.rung + 1].max(1) as u64;
        let kept_up = m.enc_frames as f64 >= self.fps as f64 * 0.75
            || (m.cap_frames >= 15
                && m.enc_frames * 20 >= m.cap_frames * 19
                && (m.encode_p95_us == 0 || m.encode_p95_us < next_us * 150 / 100));
        // Gate on throughput and queue pressure; 2.15x leaves room for two frames in flight.
        if !(m.enc_queue_p95_us < 7_000
            && superseded < 0.01
            && kept_up
            && m.decode_p95_us < next_us * 75 / 100
            && m.encode_avg_us < next_us * 215 / 100)
        {
            return None;
        }
        self.probe = Some(Probe { lever: Lever::Fps, pre_rung: self.rung, pre_net_cap: self.net_cap_kbps, remaining: 3 });
        self.clean = 0;
        self.apply(self.rung + 1, self.net_cap_kbps, REASON_PROBE, now_us, true)
    }

    fn reset_streaks(&mut self) {
        self.bad_net = 0;
        self.bad_encode = 0;
        self.bad_decode = 0;
        self.clean = 0;
    }

    fn rollback(&mut self, p: Probe, now_us: u64) -> Option<RateChange> {
        match p.lever {
            Lever::Bitrate => {
                self.bitrate_suppress_until_us = now_us + self.bitrate_backoff_s * 1_000_000;
                self.bitrate_backoff_s = (self.bitrate_backoff_s * 2).min(120);
            }
            Lever::Fps => {
                self.fps_suppress_until_us = now_us + self.fps_backoff_s * 1_000_000;
                self.fps_backoff_s = (self.fps_backoff_s * 2).min(120);
            }
        }
        self.reset_streaks();
        self.apply(p.pre_rung, p.pre_net_cap, REASON_ROLLBACK, now_us, false)
    }

    fn apply(&mut self, rung: usize, net_cap: u32, reason: u8, now_us: u64, probe: bool) -> Option<RateChange> {
        let (old_fps, old_kbps) = (self.fps, self.kbps);
        let rung = rung.min(self.ladder.len() - 1);
        let fps = self.ladder[rung];
        let cap = net_cap.clamp(self.floor_kbps, self.ceiling_kbps);
        let kbps = coupled(fps, self.ceiling_fps, cap, self.ceiling_kbps, self.floor_kbps);
        self.rung = rung;
        self.fps = fps;
        self.net_cap_kbps = cap;
        self.kbps = kbps;
        if !probe {
            self.settle_until_us = now_us + 2_000_000;
            self.increase_hold_until_us = now_us + 8_000_000;
        }
        if fps == old_fps && kbps == old_kbps {
            return None;
        }
        self.revision = self.revision.wrapping_add(1);
        Some(RateChange { old_fps, old_kbps, new_fps: fps, new_kbps: kbps, net_cap_kbps: cap, reason, revision: self.revision })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn busy(fps: u32) -> OneSecMetrics {
        OneSecMetrics {
            cap_frames: fps,
            enc_frames: fps,
            client_fresh: true,
            rtt_min_us: 2_000,
            rtt_p95_us: 3_000,
            encode_avg_us: 2_000,
            encode_p95_us: 3_000,
            pkts_expected: 5_000,
            ..Default::default()
        }
    }

    #[test]
    fn ladder_and_start() {
        let c = AdaptiveController::new(2560, 1440, 60, 120, 200_000, 0);
        assert_eq!(c.ladder, vec![30, 40, 48, 60, 72, 90, 100, 120]);
        assert_eq!((c.fps(), c.kbps()), (120, 200_000));
        let c = AdaptiveController::new(3840, 2160, 60, 75, 400_000, 0);
        assert_eq!(*c.ladder.last().unwrap(), 75);
        assert_eq!(c.kbps(), 400_000); // 4K starts at what was asked for, too
        assert_eq!(c.floor_kbps, 8_000);
    }

    #[test]
    fn standing_queue_cuts_bitrate_after_two_windows() {
        let mut c = AdaptiveController::new(1920, 1080, 60, 60, 100_000, 0);
        let mut t = 5_000_000;
        assert_eq!(c.tick(&busy(60), t), None); // baseline 2 ms
        let mut q = busy(60);
        q.rtt_min_us = 30_000;
        t += 1_000_000;
        assert_eq!(c.tick(&q, t), None);
        t += 1_000_000;
        let r = c.tick(&q, t).unwrap();
        assert_eq!((r.reason, r.new_kbps), (REASON_NETWORK, 80_000));
        assert!(c.last_net_bad());
    }

    #[test]
    fn a_long_queue_is_cut_at_once_until_it_drains() {
        let mut c = AdaptiveController::new(1920, 1080, 60, 60, 100_000, 0);
        let mut t = 0;
        let mut report = |c: &mut AdaptiveController, rtt_us, missing| {
            t += 500_000;
            c.on_report(rtt_us, 5_000, missing, t).map(|r| (r.reason, r.new_kbps))
        };
        // Within the 4 s the encoder gets to settle.
        assert_eq!(report(&mut c, 2_000, 0), None);
        assert_eq!(report(&mut c, 60_000, 0), Some((REASON_NETWORK, 70_000)));
        // The cut has to show up first.
        assert_eq!(report(&mut c, 200_000, 2_000), None);
        assert_eq!(report(&mut c, 200_000, 2_000), Some((REASON_NETWORK, 49_000)));
        // Draining: enough.
        assert_eq!(report(&mut c, 160_000, 0), None);
        assert_eq!(report(&mut c, 110_000, 0), None);
        assert_eq!(report(&mut c, 60_000, 0), None);
        assert_eq!(report(&mut c, 2_000, 0), None);
        assert_eq!(c.kbps(), 49_000);
    }

    #[test]
    fn a_short_queue_is_cut_at_once_only_when_it_overflows() {
        let mut c = AdaptiveController::new(1920, 1080, 60, 60, 100_000, 0);
        assert_eq!(c.on_report(2_000, 5_000, 0, 500_000), None);
        // 15 ms of queue: left to the 1 s windows.
        assert_eq!(c.on_report(17_000, 5_000, 0, 1_000_000), None);
        // Loss without a queue (Wi-Fi bursts): not the bitrate.
        assert_eq!(c.on_report(2_000, 5_000, 2_000, 1_500_000), None);
        assert_eq!(c.on_report(17_000, 5_000, 2_000, 2_000_000).unwrap().new_kbps, 70_000);
        // Still overflowing: a few ms less are no draining queue.
        assert_eq!(c.on_report(17_000, 5_000, 2_000, 2_500_000), None);
        assert_eq!(c.on_report(13_000, 5_000, 2_000, 2_990_000).unwrap().new_kbps, 49_000);
    }

    #[test]
    fn encoder_drops_go_straight_to_what_it_managed() {
        let mut c = AdaptiveController::new(1920, 1080, 60, 144, 100_000, 0);
        let mut m = busy(144);
        m.cap_frames = 144;
        m.enc_frames = 70;
        m.enc_superseded = 74;
        let t = 5_000_000;
        assert_eq!(c.tick(&m, t), None);
        let r = c.tick(&m, t + 1_000_000).unwrap();
        assert_eq!((r.reason, r.new_fps), (REASON_ENCODE, 60));
    }

    #[test]
    fn probe_rolls_back_with_backoff() {
        // Below its ceiling (80 of 400 Mbit/s), not to go back to it: a clean busy link probes upward.
        let mut c = AdaptiveController::new(3840, 2160, 60, 60, 400_000, 0);
        (c.net_cap_kbps, c.start_net_cap_kbps, c.kbps) = (80_000, 80_000, 80_000);
        let mut t = 5_000_000;
        let mut probe = None;
        for _ in 0..30 {
            t += 1_000_000;
            if let Some(r) = c.tick(&busy(60), t) {
                probe = Some(r);
                break;
            }
        }
        let p = probe.expect("a probe");
        assert_eq!((p.reason, p.old_kbps, p.new_kbps), (REASON_PROBE, 80_000, 84_000));
        let mut q = busy(60);
        q.rtt_min_us = 30_000;
        t += 1_000_000;
        let r = c.tick(&q, t).unwrap();
        assert_eq!((r.reason, r.new_kbps), (REASON_ROLLBACK, 80_000));
        assert_eq!(c.bitrate_backoff_s, 60);
    }

    #[test]
    fn recovers_toward_start_when_idle_and_clean() {
        let mut c = AdaptiveController::new(1920, 1080, 60, 60, 100_000, 0);
        let mut t = 5_000_000;
        let mut q = busy(60);
        c.tick(&busy(60), t);
        q.rtt_min_us = 30_000;
        for _ in 0..2 {
            t += 1_000_000;
            c.tick(&q, t);
        }
        assert_eq!(c.net_cap_kbps(), 80_000);
        let idle = OneSecMetrics { client_fresh: true, rtt_min_us: 2_000, ..Default::default() };
        let mut up = None;
        for _ in 0..20 {
            t += 1_000_000;
            if let Some(r) = c.tick(&idle, t) {
                up = Some(r);
                break;
            }
        }
        assert_eq!(up.unwrap().new_kbps, 100_000);
    }

    #[test]
    fn wan_50ms_rtt_is_not_treated_as_permanent_congestion_and_tcp_clamps() {
        let mut c = AdaptiveController::new(2560, 1440, 60, 60, 80_000, 0);
        let mut t = 5_000_000;
        let mut wan = busy(60);
        wan.rtt_min_us = 50_000;
        wan.rtt_p95_us = 55_000;
        for _ in 0..5 {
            t += 1_000_000;
            assert_eq!(c.tick(&wan, t), None);
        }
        assert_eq!(c.kbps(), 80_000);
        assert!(!c.last_net_bad());

        // Standing queue of +35 ms over 50 ms baseline (> 25 ms threshold) DOES cut.
        let mut q = wan;
        q.rtt_min_us = 85_000;
        q.rtt_p95_us = 95_000;
        t += 1_000_000;
        assert_eq!(c.tick(&q, t), None);
        t += 1_000_000;
        let cut = c.tick(&q, t).unwrap();
        assert_eq!(cut.reason, REASON_NETWORK);
        assert!(cut.new_kbps < 80_000);

        // TCP switch clamps down to 30 Mbps, and TCP queue drops trigger a cut.
        let clamp = c.clamp_for_tcp(30_000, t).unwrap();
        assert_eq!(clamp.new_kbps, 30_000);
        let mut tcp_drop = wan;
        tcp_drop.tcp_active = true;
        tcp_drop.tcp_drops = 1;
        t += 3_000_000; // past settle_until_us
        assert_eq!(c.tick(&tcp_drop, t), None);
        t += 1_000_000;
        let tcp_cut = c.tick(&tcp_drop, t).unwrap();
        assert_eq!(tcp_cut.reason, REASON_NETWORK);
        assert!(tcp_cut.new_kbps < 30_000);
    }

    #[test]
    fn a_recovery_step_the_link_cant_carry_goes_back_at_once_and_waits() {
        let mut c = AdaptiveController::new(1920, 1080, 60, 60, 100_000, 0);
        let mut t = 5_000_000;
        c.tick(&busy(60), t);
        let mut q = busy(60);
        q.rtt_min_us = 30_000;
        for _ in 0..2 {
            t += 1_000_000;
            c.tick(&q, t);
        }
        assert_eq!(c.net_cap_kbps(), 80_000);
        // Clean for 10 s: a step back up...
        let mut up = None;
        for _ in 0..20 {
            t += 1_000_000;
            if let Some(r) = c.tick(&busy(60), t) {
                up = Some(r);
                break;
            }
        }
        assert_eq!(up.unwrap().new_kbps, 100_000);
        // ...the link doesn't carry: back at the first congested second, not after two.
        t += 1_000_000;
        let r = c.tick(&q, t).unwrap();
        assert_eq!((r.reason, r.new_kbps), (REASON_ROLLBACK, 80_000));
        // And not tried again for 30 s.
        let mut again = None;
        for i in 0..60 {
            t += 1_000_000;
            if let Some(r) = c.tick(&busy(60), t) {
                again = again.or(Some((i, r.new_kbps)));
            }
        }
        let (i, kbps) = again.unwrap();
        assert!(i >= 29, "after {i} s");
        assert_eq!(kbps, 100_000);
    }

    #[test]
    fn a_start_the_link_doesnt_carry_is_cut_while_the_encoder_settles() {
        let mut c = AdaptiveController::new(3840, 2160, 60, 144, 179_000, 0);
        let mut q = busy(144);
        c.tick(&q, 1_000_000); // baseline 2 ms
        q.rtt_min_us = 30_000;
        assert_eq!(c.tick(&q, 2_000_000), None);
        let r = c.tick(&q, 3_000_000).unwrap();
        assert_eq!((r.reason, r.new_kbps), (REASON_NETWORK, 143_200));
        // The encoder is still given its time.
        let mut e = busy(144);
        e.enc_frames = 70;
        e.enc_superseded = 74;
        let mut c = AdaptiveController::new(3840, 2160, 60, 144, 179_000, 0);
        for s in 1..4 {
            assert_eq!(c.tick(&e, s * 1_000_000), None);
        }
    }

    #[test]
    fn intermittent_desktop_bursts_do_not_collapse_to_floor_and_can_recover_fps() {
        let mut c = AdaptiveController::new(3840, 2160, 60, 144, 200_000, 0);
        let mut t = 5_000_000;
        // 1-2 transient collisions in a 20-frame burst are ignored.
        let mut light = busy(20);
        light.enc_frames = 18;
        light.enc_superseded = 2;
        for _ in 0..4 {
            t += 1_000_000;
            assert_eq!(c.tick(&light, t), None);
        }
        assert_eq!(c.fps(), 144);

        // Half-second active drag (72 of 144 frames offered, 50 encoded = ~100 fps capacity):
        // drops to 100 fps rather than mistaking 50 partial-second frames for a 48 fps ceiling.
        let mut half = busy(72);
        half.enc_frames = 50;
        half.enc_superseded = 22;
        t += 1_000_000;
        assert_eq!(c.tick(&half, t), None);
        t += 1_000_000;
        let down = c.tick(&half, t).unwrap();
        assert_eq!((down.reason, down.new_fps), (REASON_ENCODE, 100));

        // Clean intermittent drags (24 frames/s, interleaved with 12-frame pauses) recover FPS.
        let burst = busy(24);
        let pause = busy(12);
        let mut probed = None;
        for i in 0..25 {
            t += 1_000_000;
            let sample = if i % 3 == 1 { &pause } else { &burst };
            if let Some(r) = c.tick(sample, t) {
                probed = Some(r);
                break;
            }
        }
        let up = probed.expect("fps recovery probe on intermittent desktop");
        assert_eq!((up.reason, up.new_fps), (REASON_PROBE, 120));
    }
}
