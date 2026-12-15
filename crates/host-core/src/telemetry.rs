//! The viewer's U_TELEMETRY report (every ~500 ms) and the per-report deltas of its cumulative
//! counters. Layout: crates/core/src/net.rs (the writer) and Proto.swift's ClientTelemetry.

use uulan_core::proto::{TELEM_F_CLOCK_VALID, TELEM_F_TEARING, TELEM_F_VSYNC};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientTelemetry {
    pub schema: u8,
    pub flags: u8,
    pub interval_ms: u16,
    pub seq: u32,
    pub last_frame_id: u32,
    pub rtt_min_us: u32,
    pub rtt_p95_us: u32,
    pub cap_to_rx_avg_us: u32,
    pub cap_to_rx_p95_us: u32,
    pub reasm_avg_us: u32,
    pub reasm_p95_us: u32,
    pub queue_avg_us: u32,
    pub queue_p95_us: u32,
    pub decode_avg_us: u32,
    pub decode_p95_us: u32,
    pub present_avg_us: u32,
    pub present_p95_us: u32,
    pub e2e_avg_us: u32,
    pub e2e_p95_us: u32,
    // Cumulative counters.
    pub frames_rx: u32,
    pub frames_rendered: u32,
    pub drops_net: u32,
    pub drops_decode: u32,
    pub nacks_sent: u32,
    pub keyframe_reqs: u32,
    pub pkts_expected: u32,
    pub pkts_missing_orig: u32,
    pub mft_queued_max: u16,
    pub decode_queue_max: u16,
    /// Schema 2: packets of frames larger than BIG_FRAME_PKTS fragments.
    pub pkts_expected_big: u32,
    pub pkts_missing_big: u32,
}

impl ClientTelemetry {
    /// The payload after the 8-byte UDP header (schema 1: 104 bytes, 2: 112).
    pub fn parse(b: &[u8]) -> Option<ClientTelemetry> {
        if b.len() < 104 || !(1..=2).contains(&b[0]) {
            return None;
        }
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let h = |o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap());
        let big = b[0] >= 2 && b.len() >= 112;
        Some(ClientTelemetry {
            schema: b[0],
            flags: b[1],
            interval_ms: h(2),
            seq: u(4),
            last_frame_id: u(8),
            rtt_min_us: u(12),
            rtt_p95_us: u(16),
            cap_to_rx_avg_us: u(20),
            cap_to_rx_p95_us: u(24),
            reasm_avg_us: u(28),
            reasm_p95_us: u(32),
            queue_avg_us: u(36),
            queue_p95_us: u(40),
            decode_avg_us: u(44),
            decode_p95_us: u(48),
            present_avg_us: u(52),
            present_p95_us: u(56),
            e2e_avg_us: u(60),
            e2e_p95_us: u(64),
            frames_rx: u(68),
            frames_rendered: u(72),
            drops_net: u(76),
            drops_decode: u(80),
            nacks_sent: u(84),
            keyframe_reqs: u(88),
            pkts_expected: u(92),
            pkts_missing_orig: u(96),
            mft_queued_max: h(100),
            decode_queue_max: h(102),
            pkts_expected_big: if big { u(104) } else { 0 },
            pkts_missing_big: if big { u(108) } else { 0 },
        })
    }

    pub fn clock_valid(&self) -> bool {
        self.flags & TELEM_F_CLOCK_VALID != 0
    }
    pub fn vsync(&self) -> bool {
        self.flags & TELEM_F_VSYNC != 0
    }
    pub fn tearing(&self) -> bool {
        self.flags & TELEM_F_TEARING != 0
    }
}

/// One report with its counters turned into per-report deltas.
#[derive(Clone, Copy, Debug, Default)]
pub struct TelemetryDelta {
    pub raw: ClientTelemetry,
    pub received_us: u64,
    pub frames_rx: u32,
    pub frames_rendered: u32,
    pub drops_net: u32,
    pub drops_decode: u32,
    pub nacks_sent: u32,
    pub keyframe_reqs: u32,
    pub pkts_expected: u32,
    pub pkts_missing_orig: u32,
    pub pkts_expected_big: u32,
    pub pkts_missing_big: u32,
}

/// Collects reports between two metrics ticks: drops duplicates and reordered ones, computes deltas.
#[derive(Default)]
pub struct TelemetryInbox {
    prev: Option<ClientTelemetry>,
    pending: Vec<TelemetryDelta>,
    last_rx_us: u64,
}

impl TelemetryInbox {
    pub fn push(&mut self, t: ClientTelemetry, now_us: u64) {
        let p = self.prev.unwrap_or_default();
        if let Some(prev) = &self.prev {
            // Duplicate or older (tolerating u32 wrap-around).
            let diff = t.seq.wrapping_sub(prev.seq);
            if diff == 0 || diff > 1 << 31 {
                return;
            }
        }
        self.pending.push(TelemetryDelta {
            raw: t,
            received_us: now_us,
            frames_rx: t.frames_rx.wrapping_sub(p.frames_rx),
            frames_rendered: t.frames_rendered.wrapping_sub(p.frames_rendered),
            drops_net: t.drops_net.wrapping_sub(p.drops_net),
            drops_decode: t.drops_decode.wrapping_sub(p.drops_decode),
            nacks_sent: t.nacks_sent.wrapping_sub(p.nacks_sent),
            keyframe_reqs: t.keyframe_reqs.wrapping_sub(p.keyframe_reqs),
            pkts_expected: t.pkts_expected.wrapping_sub(p.pkts_expected),
            pkts_missing_orig: t.pkts_missing_orig.wrapping_sub(p.pkts_missing_orig),
            pkts_expected_big: t.pkts_expected_big.wrapping_sub(p.pkts_expected_big),
            pkts_missing_big: t.pkts_missing_big.wrapping_sub(p.pkts_missing_big),
        });
        if self.pending.len() > 64 {
            self.pending.remove(0);
        }
        self.prev = Some(t);
        self.last_rx_us = now_us;
    }

    /// The deltas since the last call, and when the newest report arrived (0: never).
    pub fn take(&mut self) -> (Vec<TelemetryDelta>, u64) {
        (std::mem::take(&mut self.pending), self.last_rx_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(seq: u32, exp: u32, miss: u32) -> Vec<u8> {
        let mut b = vec![0u8; 112];
        b[0] = 2;
        b[4..8].copy_from_slice(&seq.to_le_bytes());
        b[12..16].copy_from_slice(&3100u32.to_le_bytes());
        b[92..96].copy_from_slice(&exp.to_le_bytes());
        b[96..100].copy_from_slice(&miss.to_le_bytes());
        b[104..108].copy_from_slice(&(exp / 2).to_le_bytes());
        b
    }

    #[test]
    fn parses_both_schemas() {
        let b = report(7, 5000, 250);
        let t = ClientTelemetry::parse(&b).unwrap();
        assert_eq!((t.seq, t.rtt_min_us, t.pkts_expected, t.pkts_missing_orig, t.pkts_expected_big), (7, 3100, 5000, 250, 2500));
        let mut v1 = b[..104].to_vec();
        v1[0] = 1;
        assert_eq!(ClientTelemetry::parse(&v1).unwrap().pkts_expected_big, 0);
        assert!(ClientTelemetry::parse(&b[..100]).is_none());
        let mut bad = b.clone();
        bad[0] = 9;
        assert!(ClientTelemetry::parse(&bad).is_none());
    }

    #[test]
    fn deltas_skip_duplicates_and_wrap() {
        let mut inbox = TelemetryInbox::default();
        let t = |s, e, m| ClientTelemetry::parse(&report(s, e, m)).unwrap();
        inbox.push(t(u32::MAX, u32::MAX - 10, 0), 1);
        inbox.push(t(u32::MAX, 0, 0), 2); // duplicate seq
        inbox.push(t(0, 90, 5), 3); // wrapped
        inbox.push(t(u32::MAX - 1, 0, 0), 4); // older
        let (d, last) = inbox.take();
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].pkts_expected, 101);
        assert_eq!(d[1].pkts_missing_orig, 5);
        assert_eq!(last, 3);
        assert!(inbox.take().0.is_empty());
    }
}
