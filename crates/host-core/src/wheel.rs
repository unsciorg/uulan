//! Whole wheel notches out of a trackpad's small steps, for programs that count wheel messages
//! instead of adding up how far each one goes (most games): they would take every one of the many
//! steps a second for a notch of its own.

/// One wheel notch in the units scrolls are sent in (Windows' WHEEL_DELTA).
pub const NOTCH: i32 = 120;

/// The fingers rested this long: what is left of the last notch is forgotten.
const PAUSE_US: u64 = 400_000;

#[derive(Default)]
pub struct Notches {
    rest: (i32, i32),
    last_us: Option<u64>,
}

impl Notches {
    /// Adds a step and returns how many whole notches are due, (right, up). The first one of a
    /// movement comes after half a notch, so that a short one does something too.
    pub fn add(&mut self, dx: i16, dy: i16, now_us: u64) -> (i32, i32) {
        if self.last_us.is_none_or(|t| now_us.saturating_sub(t) > PAUSE_US) {
            self.rest = (dx.signum() as i32 * NOTCH / 2, dy.signum() as i32 * NOTCH / 2);
        }
        self.last_us = Some(now_us);
        (due(&mut self.rest.0, dx), due(&mut self.rest.1, dy))
    }
}

fn due(rest: &mut i32, step: i16) -> i32 {
    let step = step as i32;
    if step.signum() * rest.signum() < 0 {
        *rest = 0; // turned round
    }
    *rest += step;
    let n = *rest / NOTCH;
    *rest -= n * NOTCH;
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_steps_add_up_to_notches() {
        // 600 units in 100 steps of a trackpad at 120 Hz: the five notches they are worth (the
        // first half a notch early), not 100.
        let mut n = Notches::default();
        let due: Vec<i32> = (0..100).map(|i| n.add(0, -6, i * 8_333).1).collect();
        assert_eq!(due.iter().sum::<i32>(), -5);
        assert!(due.iter().all(|&d| d == 0 || d == -1), "{due:?}");
        assert_eq!(due.iter().position(|&d| d != 0), Some(9));
    }

    #[test]
    fn a_fast_step_brings_several() {
        let mut n = Notches::default();
        assert_eq!(n.add(0, 300, 0), (0, 3)); // 60 + 300 = 3 notches
        assert_eq!(n.add(0, 119, 8_000), (0, 0));
        assert_eq!(n.add(0, 1, 16_000), (0, 1));
    }

    #[test]
    fn a_turn_or_a_pause_leaves_nothing_over() {
        let mut n = Notches::default();
        assert_eq!(n.add(0, 59, 0), (0, 0)); // 1 short of a notch
        assert_eq!(n.add(0, -119, 8_000), (0, 0)); // the other way: from 0
        assert_eq!(n.add(0, -1, 16_000), (0, -1));
        assert_eq!(n.add(0, -119, 24_000), (0, 0));
        assert_eq!(n.add(0, -10, 24_000 + PAUSE_US + 1), (0, 0)); // a new movement
    }

    #[test]
    fn both_ways_at_once() {
        let mut n = Notches::default();
        assert_eq!(n.add(-60, 180, 0), (-1, 2));
    }
}
