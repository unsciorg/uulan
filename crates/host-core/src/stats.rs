//! Per-stage duration samples (microseconds) summarized as count, avg, p95 and max.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageSummary {
    pub count: u64,
    pub sum_us: u64,
    pub avg_us: u64,
    pub p95_us: u64,
    pub max_us: u64,
}

impl StageSummary {
    /// One summary for a stage measured elsewhere as a running sum and count (no percentile).
    pub fn from_sum(count: u64, sum_us: u64, max_us: u64) -> Self {
        let avg = if count > 0 { sum_us / count } else { 0 };
        StageSummary { count, sum_us, avg_us: avg, p95_us: max_us.max(avg), max_us }
    }
}

/// Bounded memory: past `cap` samples new ones overwrite old ones in stride.
#[derive(Clone, Debug)]
pub struct StageSampler {
    samples: Vec<u64>,
    count: u64,
    sum_us: u64,
    max_us: u64,
    cap: usize,
}

impl Default for StageSampler {
    fn default() -> Self {
        Self::new(512)
    }
}

impl StageSampler {
    pub fn new(cap: usize) -> Self {
        StageSampler { samples: Vec::with_capacity(cap.min(128)), count: 0, sum_us: 0, max_us: 0, cap: cap.max(1) }
    }

    pub fn record(&mut self, us: u64) {
        self.count += 1;
        self.sum_us = self.sum_us.wrapping_add(us);
        self.max_us = self.max_us.max(us);
        if self.samples.len() < self.cap {
            self.samples.push(us);
        } else {
            let i = (self.count % self.cap as u64) as usize;
            self.samples[i] = us;
        }
    }

    /// The summary since the last call; starts over.
    pub fn take(&mut self) -> StageSummary {
        let count = std::mem::take(&mut self.count);
        let sum_us = std::mem::take(&mut self.sum_us);
        let max_us = std::mem::take(&mut self.max_us);
        if count == 0 {
            self.samples.clear();
            return StageSummary::default();
        }
        let avg_us = sum_us / count;
        let p95_us = if self.samples.is_empty() {
            avg_us
        } else {
            self.samples.sort_unstable();
            let n = self.samples.len();
            let idx = ((n * 95).div_ceil(100)).saturating_sub(1).min(n - 1);
            self.samples[idx]
        };
        self.samples.clear();
        StageSummary { count, sum_us, avg_us, p95_us, max_us }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p95_and_reset() {
        let mut s = StageSampler::new(512);
        for i in 1..=100 {
            s.record(i);
        }
        let t = s.take();
        assert_eq!((t.count, t.avg_us, t.p95_us, t.max_us), (100, 50, 95, 100));
        assert_eq!(s.take(), StageSummary::default());
    }

    #[test]
    fn bounded() {
        let mut s = StageSampler::new(4);
        for i in 0..1000 {
            s.record(i);
        }
        let t = s.take();
        assert_eq!(t.count, 1000);
        assert_eq!(t.max_us, 999);
    }
}
