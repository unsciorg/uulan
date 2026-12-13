//! Bitrate control from the viewer's telemetry (U_TELEMETRY, every ~500 ms).
//!
//! The signal is queueing delay: the smallest RTT of each report (the viewer pings every 50 ms)
//! against the smallest seen over the last 20 s. A standing queue (the link can't carry the
//! bitrate) raises every RTT in the report; a Wi-Fi radio that leaves the channel for ~90 ms
//! twice a second (a Mac's AWDL) raises only some, so it doesn't count — and neither does the
//! loss it causes (~10-20 % in bursts, repaired by NACKs): cutting the bitrate wouldn't stop it.
//! Congestion cuts the bitrate 20 %; clean reports raise it 15 % a second (4 % near the level of
//! the last cut), but only while the stream uses most of it, so an idle desktop doesn't ramp an
//! untested target up to the ceiling.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Sessions with telemetry start at most here and ramp up while the link stays clean.
pub const START_KBPS: u32 = 100_000;
const FLOOR_KBPS: u32 = 5_000;
const BASE_WINDOW: Duration = Duration::from_secs(20);
/// Queueing delay (µs) above the base RTT that means congestion (floor; scales with base/2 for WAN).
const QUEUE_CONGESTED_US: u32 = 15_000;
const QUEUE_CLEAN_US: u32 = 4_000;
const LOSS_CONGESTED: f64 = 0.30;
const CUT_HOLD: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Report {
    pub seq: u32,
    pub rtt_min_us: u32,
    pub rtt_p95_us: u32,
    pub drops: u32,
    pub expected: u32,
    pub missing: u32,
}

impl Report {
    /// Telemetry payload after the 8-byte UDP header (schema 1: 104 bytes, 2: 112).
    pub fn parse(b: &[u8]) -> Option<Report> {
        if b.len() < 104 || !(1..=2).contains(&b[0]) {
            return None;
        }
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        Some(Report { seq: u(4), rtt_min_us: u(12), rtt_p95_us: u(16), drops: u(76), expected: u(92), missing: u(96) })
    }
}

pub struct RateControl {
    ceiling: u32,
    target: u32,
    rtt_hist: VecDeque<(Instant, u32)>,
    prev: Option<Report>,
    hold_until: Instant,
    clean: u32,
    /// Consecutive reports with heavy loss: one can be a keyframe that met a Wi-Fi stall.
    lossy: u32,
    /// Target just before the last cut: ramp gently near it.
    last_cut_from: Option<u32>,
    sent: (Instant, u64),
}

impl RateControl {
    pub fn new(ceiling: u32, start: u32, now: Instant) -> Self {
        RateControl {
            ceiling,
            target: start.min(ceiling),
            rtt_hist: VecDeque::new(),
            prev: None,
            hold_until: now,
            clean: 0,
            lossy: 0,
            last_cut_from: None,
            sent: (now, 0),
        }
    }

    #[cfg(test)]
    fn target(&self) -> u32 {
        self.target
    }

    /// Caps the target bitrate when switching video to TCP so WAN links start gently (e.g. 30 Mbps)
    /// and ramp up cleanly from there.
    pub fn clamp_for_tcp(&mut self, cap_kbps: u32, now: Instant) -> Option<u32> {
        let cap = cap_kbps.clamp(FLOOR_KBPS.min(self.ceiling), self.ceiling);
        if self.target <= cap {
            return None;
        }
        self.target = cap;
        self.clean = 0;
        self.lossy = 0;
        self.hold_until = now + CUT_HOLD;
        Some(cap)
    }

    /// `sent_bytes`: video bytes sent so far (cumulative, UDP + TCP).
    /// `tcp_congested`: true if the TCP video sender experienced queue drops or heavy write stalls.
    /// Returns the new target and why.
    pub fn on_report(&mut self, r: Report, sent_bytes: u64, tcp_congested: bool, now: Instant) -> Option<(u32, String)> {
        let Some(prev) = self.prev.replace(r) else {
            self.sent = (now, sent_bytes);
            return None;
        };
        if r.seq == prev.seq {
            return None;
        }
        let dt = now.saturating_duration_since(self.sent.0).as_secs_f64().max(0.05);
        let used_kbps = (sent_bytes.saturating_sub(self.sent.1) as f64 * 8.0 / dt / 1000.0) as u32;
        self.sent = (now, sent_bytes);
        let dexp = r.expected.wrapping_sub(prev.expected);
        let dmiss = r.missing.wrapping_sub(prev.missing).min(dexp);
        let loss = if dexp >= 200 { dmiss as f64 / dexp as f64 } else { 0.0 };

        let rtt = r.rtt_min_us;
        if rtt > 0 {
            self.rtt_hist.push_back((now, rtt));
        }
        while self.rtt_hist.front().is_some_and(|(t, _)| now.saturating_duration_since(*t) > BASE_WINDOW) {
            self.rtt_hist.pop_front();
        }
        let base = self.rtt_hist.iter().map(|x| x.1).min().unwrap_or(rtt);
        let queue = rtt.saturating_sub(base);
        let why = || {
            format!(
                "rtt min {:.1} ms (base {:.1}), loss {:.1} %, tcp_cong={}, using {:.0} Mbit/s",
                rtt as f64 / 1000.0,
                base as f64 / 1000.0,
                loss * 100.0,
                tcp_congested,
                used_kbps as f64 / 1000.0
            )
        };

        // Relative queueing delay works on both 1 ms LANs and ~50 ms cross-ISP links without
        // falsely treating a 50 ms baseline RTT as permanent congestion.
        let delay_bad = rtt > 0 && base > 0 && queue > QUEUE_CONGESTED_US.max(base / 2);
        self.lossy = if loss > LOSS_CONGESTED { self.lossy + 1 } else { 0 };
        if delay_bad || self.lossy >= 2 || tcp_congested {
            self.clean = 0;
            if now < self.hold_until {
                return None;
            }
            let new = (self.target as u64 * 8 / 10) as u32;
            let new = new.max(FLOOR_KBPS.min(self.target));
            if new == self.target {
                return None;
            }
            self.last_cut_from = Some(self.target);
            self.target = new;
            self.hold_until = now + CUT_HOLD;
            return Some((new, why()));
        }
        let clean_limit = QUEUE_CLEAN_US.max(base / 4);
        if rtt == 0 || queue >= clean_limit || self.lossy > 0 {
            self.clean = 0;
            return None;
        }
        self.clean += 1;
        let busy = used_kbps as u64 * 10 >= self.target as u64 * 6;
        if self.clean < 2 || now < self.hold_until || self.target >= self.ceiling || !busy {
            return None;
        }
        self.clean = 0;
        let near_cut = self.last_cut_from.is_some_and(|c| self.target as u64 * 100 >= c as u64 * 85);
        let step = if near_cut { 104 } else { 115 };
        let new = ((self.target as u64 * step / 100) as u32).min(self.ceiling);
        if new == self.target {
            return None;
        }
        self.target = new;
        Some((new, why()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sim {
        rc: RateControl,
        t: Instant,
        seq: u32,
        bytes: u64,
        exp: u32,
        miss: u32,
    }

    impl Sim {
        fn new(ceiling: u32, start: u32) -> Sim {
            let t = Instant::now();
            let mut s = Sim { rc: RateControl::new(ceiling, start, t), t, seq: 0, bytes: 0, exp: 0, miss: 0 };
            s.step(3_000, 0.0, 1.0);
            s
        }
        /// One 500 ms report; `use_frac`: share of the target the stream used; returns the change.
        fn step(&mut self, rtt_min: u32, loss: f64, use_frac: f64) -> Option<u32> {
            self.step_tcp(rtt_min, loss, use_frac, false)
        }
        fn step_tcp(&mut self, rtt_min: u32, loss: f64, use_frac: f64, tcp_congested: bool) -> Option<u32> {
            self.t += Duration::from_millis(500);
            self.seq += 1;
            self.bytes += (self.rc.target() as f64 * use_frac * 1000.0 / 8.0 * 0.5) as u64;
            self.exp += 1000;
            self.miss += (1000.0 * loss) as u32;
            let r = Report { seq: self.seq, rtt_min_us: rtt_min, rtt_p95_us: 90_000, expected: self.exp, missing: self.miss, drops: 0 };
            self.rc.on_report(r, self.bytes, tcp_congested, self.t).map(|x| x.0)
        }
    }

    #[test]
    fn parses_schema_2() {
        let mut b = vec![0u8; 112];
        b[0] = 2;
        b[4..8].copy_from_slice(&7u32.to_le_bytes());
        b[12..16].copy_from_slice(&3100u32.to_le_bytes());
        b[92..96].copy_from_slice(&5000u32.to_le_bytes());
        b[96..100].copy_from_slice(&250u32.to_le_bytes());
        let r = Report::parse(&b).unwrap();
        assert_eq!((r.seq, r.rtt_min_us, r.expected, r.missing), (7, 3100, 5000, 250));
        assert!(Report::parse(&b[..100]).is_none());
        b[0] = 9;
        assert!(Report::parse(&b).is_none());
    }

    #[test]
    fn standing_queue_cuts_with_hold() {
        let mut s = Sim::new(400_000, 200_000);
        assert_eq!(s.step(3_000, 0.0, 1.0), None);
        assert_eq!(s.step(40_000, 0.0, 1.0), Some(160_000));
        // Held for a second: the cut has to show up first.
        assert_eq!(s.step(40_000, 0.0, 1.0), None);
        assert_eq!(s.step(40_000, 0.0, 1.0), Some(128_000));
    }

    #[test]
    fn wifi_stall_loss_and_rtt_spikes_do_not_cut() {
        // Periodic stalls: p95 RTT 90 ms and 15 % loss, but the smallest RTT stays low.
        let mut s = Sim::new(400_000, 100_000);
        for _ in 0..10 {
            assert!(s.step(3_500, 0.15, 1.0).map_or(true, |k| k > 100_000));
        }
        assert!(s.rc.target() > 100_000);
    }

    #[test]
    fn heavy_loss_cuts_only_when_it_persists() {
        let mut s = Sim::new(400_000, 100_000);
        assert_eq!(s.step(3_000, 0.4, 1.0), None);
        assert_eq!(s.step(3_000, 0.0, 1.0), None);
        assert_eq!(s.step(3_000, 0.4, 1.0), None);
        assert_eq!(s.step(3_000, 0.4, 1.0), Some(80_000));
    }

    #[test]
    fn ramps_only_when_used() {
        let mut s = Sim::new(400_000, 100_000);
        for _ in 0..10 {
            assert_eq!(s.step(3_000, 0.0, 0.1), None); // static desktop
        }
        assert_eq!(s.rc.target(), 100_000);
        let mut ups = 0;
        for _ in 0..40 {
            if s.step(3_000, 0.0, 0.9).is_some() {
                ups += 1;
            }
        }
        assert!(ups > 3);
        assert_eq!(s.rc.target(), 400_000);
    }

    #[test]
    fn gentle_near_last_cut_and_floor() {
        let mut s = Sim::new(400_000, 200_000);
        s.step(3_000, 0.0, 1.0);
        assert_eq!(s.step(50_000, 0.0, 1.0), Some(160_000));
        assert_eq!(s.step(3_000, 0.0, 1.0), None);
        let up = s.step(3_000, 0.0, 1.0).unwrap();
        assert_eq!(up, 184_000); // 15 %: 160 is below 85 % of 200
        s.step(3_000, 0.0, 1.0);
        assert_eq!(s.step(3_000, 0.0, 1.0), Some(191_360)); // 4 % near the old level
        for _ in 0..60 {
            s.step(60_000, 0.5, 1.0);
        }
        assert_eq!(s.rc.target(), FLOOR_KBPS);
    }

    #[test]
    fn wan_50ms_rtt_does_not_falsely_cut_and_tcp_starts_at_30mbps() {
        let t = Instant::now();
        let mut s = Sim { rc: RateControl::new(100_000, 100_000, t), t, seq: 0, bytes: 0, exp: 0, miss: 0 };
        assert_eq!(s.rc.clamp_for_tcp(30_000, s.t), Some(30_000));
        assert_eq!(s.rc.target(), 30_000);
        // Stable ~50 ms WAN RTT (jitter 48..55 ms) must not cut bitrate, and should ramp up.
        for rtt in [50_000, 52_000, 49_000, 53_000, 50_000, 51_000, 50_000, 50_000] {
            let res = s.step(rtt, 0.0, 0.9);
            assert!(res.map_or(true, |k| k >= 30_000));
        }
        assert!(s.rc.target() > 30_000);
        // Real standing queue (+35 ms over 49 ms base -> 84 ms) cuts bitrate.
        let before = s.rc.target();
        assert_eq!(s.step(84_000, 0.0, 0.9), Some((before as u64 * 8 / 10) as u32));
        // TCP congestion signal cuts bitrate after hold expires.
        s.t += Duration::from_secs(2);
        let before2 = s.rc.target();
        assert_eq!(s.step_tcp(50_000, 0.0, 0.9, true), Some((before2 as u64 * 8 / 10) as u32));
    }
}
