//! Stream adaptation, written once for every host: every 500 ms the session hands in what the
//! platform measured (capture, encode, send) and the viewer's reports; once a second this decides
//! the UDP pacing rate, the frame rate and bitrate, and the resolution step on a congested link.

pub mod controller;
pub mod pace;

pub use controller::{AdaptiveController, OneSecMetrics, RateChange};
pub use pace::PaceController;

use crate::stats::StageSummary;
use crate::telemetry::TelemetryDelta;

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

/// Wi-Fi: when the link stays congested although the bitrate was already cut, lower the
/// resolution one step instead of starving every frame of bits; step back up after 30 s without
/// congestion. Clean seconds count on a still screen too.
#[derive(Debug, Default)]
struct CongestLadder {
    level: usize,
    net_bad: std::collections::VecDeque<bool>,
    clean_secs: u32,
    hold_until_us: u64,
}

impl CongestLadder {
    fn tick(&mut self, m: &OneSecMetrics, ctrl: &AdaptiveController, now_us: u64) -> Option<Action> {
        let active = m.enc_frames >= 10;
        if active {
            self.net_bad.push_back(ctrl.last_net_bad());
            if self.net_bad.len() > 8 {
                self.net_bad.pop_front();
            }
        }
        if ctrl.last_net_bad() {
            self.clean_secs = 0;
        } else if active || m.client_fresh {
            self.clean_secs += 1;
        }
        if now_us < self.hold_until_us {
            return None;
        }
        let bad = self.net_bad.iter().filter(|b| **b).count();
        let cut = ctrl.kbps() as u64 <= ctrl.initial_kbps() as u64 * 6 / 10;
        if active && bad >= 4 && cut && self.level + 1 < CONGEST_SCALES.len() {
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

    /// One 500 ms tick. `hidden`: the viewer's window is minimized (no resolution steps then).
    pub fn tick(&mut self, h: &HostInterval, deltas: &[TelemetryDelta], last_rx_us: u64, hidden: bool, now_us: u64) -> Vec<Action> {
        let a = &mut self.accum;
        a.cap_frames += h.cap_frames;
        a.enc_frames += h.enc_frames;
        a.enc_superseded += h.enc_superseded;
        a.enc_queue_p95_us = a.enc_queue_p95_us.max(h.enc_queue.p95_us);
        self.enc_sum_us = self.enc_sum_us.wrapping_add(h.encode.sum_us);
        a.encode_p95_us = a.encode_p95_us.max(h.encode.p95_us);
        a.send_queue_p95_us = a.send_queue_p95_us.max(h.send_queue.p95_us);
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
        self.ticks += 1;
        if self.ticks % 2 != 0 {
            return Vec::new();
        }

        // Once a second.
        let rx_age = now_us.saturating_sub(last_rx_us);
        let mut m = std::mem::take(&mut self.accum);
        m.client_fresh = self.telemetry && self.client_reports > 0 && last_rx_us > 0 && rx_age <= 2_000_000;
        m.encode_avg_us = if m.enc_frames > 0 { self.enc_sum_us / m.enc_frames as u64 } else { 0 };
        self.enc_sum_us = 0;
        self.client_reports = 0;

        let mut out = Vec::new();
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
        if let Some(c) = self.ctrl.tick(&m, now_us) {
            out.push(Action::Rate(c));
        }
        if !hidden {
            if let Some(c) = self.congest.tick(&m, &self.ctrl, now_us) {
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
    fn evaluates_once_a_second_and_steps_resolution_down() {
        let ctrl = AdaptiveController::new(1920, 1080, 60, 60, 100_000, 0);
        let mut a = Adaptation::new(ctrl, PaceController::default(), true);
        let host = HostInterval { cap_frames: 30, enc_frames: 30, ..Default::default() };
        let mut t = 5_000_000u64;
        let mut congest = None;
        let mut rates = 0;
        for i in 0..80 {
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
        assert!(kbps <= 60_000);
    }
}
