//! Picks the UDP pacing rate from the viewer's loss reports (1 Hz). Large frames (keyframes,
//! scene changes, 4K) are sent at this rate. A hop slower than the host's port (Wi-Fi, a 100 Mbit
//! port, a NIC ring) drops the tail of a line-rate burst: that loss shows up in large frames only.
//! Then the rate goes down 30 %; after 3 clean seconds (and 15 s after the last cut) it goes back
//! up 15 %, between `MIN_MBPS` and the maximum. Loss that hits small frames as much as large ones
//! is random, not bursts: slowing down wouldn't help, NACKs handle it.

use crate::udp::DEFAULT_PACE_MBPS;

pub const MIN_MBPS: u32 = 100;
pub const MAX_MBPS: u32 = 900;

#[derive(Debug)]
pub struct PaceController {
    max_mbps: u32,
    mbps: u32,
    clean_secs: u32,
    hold_until_us: u64,
    probe_hold_until_us: u64,
    random_loss_until_us: u64,
}

impl Default for PaceController {
    fn default() -> Self {
        Self::new(MAX_MBPS)
    }
}

impl PaceController {
    /// `max_mbps`: upper bound (a host option can lower it, and the starting rate with it).
    pub fn new(max_mbps: u32) -> Self {
        let max_mbps = max_mbps.max(MIN_MBPS);
        PaceController {
            max_mbps,
            mbps: (DEFAULT_PACE_MBPS as u32).min(max_mbps),
            clean_secs: 0,
            hold_until_us: 0,
            probe_hold_until_us: 0,
            random_loss_until_us: 0,
        }
    }

    pub fn mbps(&self) -> u32 {
        self.mbps
    }

    /// Pacing can't help with the current loss: the bitrate controller may act on it.
    pub fn bitrate_may_cut(&self, now_us: u64) -> bool {
        self.mbps <= MIN_MBPS || now_us < self.random_loss_until_us
    }

    /// Returns the new rate when it changed.
    pub fn tick(&mut self, expected: u32, missing: u32, expected_big: u32, missing_big: u32, fresh: bool, now_us: u64) -> Option<u32> {
        // Judge only with fresh reports and enough large-frame traffic (an idle desktop sends little).
        if !fresh || expected_big < 200 {
            return None;
        }
        let loss_big = missing_big.min(expected_big) as f64 / expected_big as f64;
        let exp_small = expected.saturating_sub(expected_big);
        let miss_small = missing.saturating_sub(missing_big);
        // Not enough small frames to compare against: assume bursts (the usual cause).
        let loss_small = if exp_small >= 200 { miss_small.min(exp_small) as f64 / exp_small as f64 } else { 0.0 };
        if loss_big > 0.02 {
            self.clean_secs = 0;
            if loss_big <= 2.0 * loss_small + 0.005 {
                self.random_loss_until_us = now_us + 5_000_000;
                return None;
            }
            // Reports lag by up to a second: let a cut show up before cutting again.
            if now_us < self.hold_until_us {
                return None;
            }
            let new = (self.mbps * 7 / 10).max(MIN_MBPS);
            if new == self.mbps {
                return None;
            }
            self.hold_until_us = now_us + 1_500_000;
            self.probe_hold_until_us = now_us + 15_000_000;
            self.mbps = new;
            return Some(new);
        }
        if loss_big >= 0.003 {
            self.clean_secs = 0;
            return None;
        }
        self.clean_secs += 1;
        if self.clean_secs < 3 || self.mbps >= self.max_mbps || now_us < self.probe_hold_until_us {
            return None;
        }
        self.clean_secs = 0;
        self.mbps = (self.mbps * 115 / 100).min(self.max_mbps);
        Some(self.mbps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_loss_cuts_then_recovers() {
        let mut p = PaceController::default();
        let mut t = 10_000_000;
        assert_eq!(p.tick(2000, 100, 1000, 100, true, t), Some(525));
        t += 1_000_000;
        assert_eq!(p.tick(2000, 100, 1000, 100, true, t), None); // held
        t += 1_000_000;
        assert_eq!(p.tick(2000, 100, 1000, 100, true, t), Some(367));
        // Clean: back up only after 15 s since the cut.
        let mut ups = vec![];
        for _ in 0..30 {
            t += 1_000_000;
            if let Some(m) = p.tick(2000, 0, 1000, 0, true, t) {
                ups.push(m);
            }
        }
        assert_eq!(ups.first(), Some(&422));
    }

    #[test]
    fn random_loss_leaves_pacing_alone() {
        let mut p = PaceController::default();
        assert_eq!(p.tick(2000, 100, 1000, 50, true, 1), None);
        assert!(p.bitrate_may_cut(2));
        assert!(!p.bitrate_may_cut(6_000_000));
        assert_eq!(p.mbps(), 750);
    }

    #[test]
    fn needs_fresh_big_traffic() {
        let mut p = PaceController::new(600);
        assert_eq!(p.mbps(), 600);
        assert_eq!(p.tick(2000, 100, 100, 100, true, 1), None);
        assert_eq!(p.tick(2000, 100, 1000, 100, false, 1), None);
    }
}
