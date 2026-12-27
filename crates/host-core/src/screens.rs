//! Which display a session streams while displays come and go under it. A monitor that is unplugged
//! or switched off takes the picture with it: the session goes on with another one, or with a
//! virtual one if there is none left, and returns when its own is back. The platform looks and
//! moves (`HostSession::look`, `go_to`); what to do and when is decided here, once.

use std::time::{Duration, Instant};

/// Where a session's picture can come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The display the session is for.
    Home,
    /// Another one of the host's own: the main one.
    Other,
    /// A virtual one the size of the viewer's screen, standing in while the host has none.
    Virtual,
}

/// What a look at the displays finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// Where the picture comes from. None: that display is gone and the picture stands still.
    pub on: Option<Place>,
    /// The display the session is for is there (never, for one that began without any).
    pub home: bool,
    /// The host has a display of its own.
    pub real: bool,
}

/// How often to look, and while something is off.
const CALM: Duration = Duration::from_secs(1);
const ALERT: Duration = Duration::from_millis(250);
/// How long the display must be gone before the picture moves: one that wakes up or changes its
/// mode can drop off for a moment. Longer when that means making a virtual one.
const GONE: Duration = Duration::from_secs(1);
const ALL_GONE: Duration = Duration::from_secs(2);
/// How long one must be back before the picture returns to it; doubled, up to the limit, for one
/// that drops off again within `STEADY` of that (a loose cable).
const BACK: Duration = Duration::from_secs(2);
const BACK_MAX: Duration = Duration::from_secs(60);
const STEADY: Duration = Duration::from_secs(30);
/// Before trying again after a move that failed; doubled, up to the limit.
const RETRY: Duration = Duration::from_secs(3);
const RETRY_MAX: Duration = Duration::from_secs(30);

pub(crate) struct Watch {
    /// Where the picture should be instead, and since when.
    off: Option<(Place, Instant)>,
    back: Duration,
    /// The picture last returned to a display then.
    returned: Option<Instant>,
    /// The last move failed: not before then, and how long the next wait is.
    retry: Option<(Instant, Duration)>,
}

impl Default for Watch {
    fn default() -> Self {
        Watch { off: None, back: BACK, returned: None, retry: None }
    }
}

impl Watch {
    pub fn every(&self) -> Duration {
        if self.off.is_some() {
            ALERT
        } else {
            CALM
        }
    }

    /// Takes in a look: where to move the picture now, if anywhere.
    pub fn look(&mut self, seen: Seen, now: Instant) -> Option<Place> {
        let want = if seen.home {
            Place::Home
        } else if seen.real {
            Place::Other
        } else {
            Place::Virtual
        };
        if seen.on == Some(want) {
            (self.off, self.retry) = (None, None);
            return None;
        }
        if seen.on.is_none() && self.off.is_none() {
            let again = self.returned.take().is_some_and(|t| now - t < STEADY);
            self.back = if again { (self.back * 2).min(BACK_MAX) } else { BACK };
        }
        let since = match self.off {
            Some((w, t)) if w == want => t,
            // (What failed was going somewhere else.)
            _ => {
                self.retry = None;
                now
            }
        };
        self.off = Some((want, since));
        let wait = match (seen.on, want) {
            (None, Place::Virtual) => ALL_GONE,
            (None, _) => GONE,
            (Some(_), _) => self.back,
        };
        (now - since >= wait && self.retry.is_none_or(|(t, _)| now >= t)).then_some(want)
    }

    /// How the move `look` asked for went. True for the first failure in a row.
    pub fn moved(&mut self, to: Place, ok: bool, now: Instant) -> bool {
        if ok {
            (self.off, self.retry) = (None, None);
            if to != Place::Virtual {
                self.returned = Some(now);
            }
            return false;
        }
        let wait = self.retry.map_or(RETRY, |(_, w)| w);
        let first = self.retry.is_none();
        self.retry = Some((now + wait, (wait * 2).min(RETRY_MAX)));
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON_HOME: Seen = Seen { on: Some(Place::Home), home: true, real: true };
    const ALL_ARE_GONE: Seen = Seen { on: None, home: false, real: false };
    const STAND_IN: Seen = Seen { on: Some(Place::Virtual), home: false, real: false };
    /// On the virtual one, the session's own is back.
    const HOME_BACK: Seen = Seen { on: Some(Place::Virtual), home: true, real: true };

    /// A host whose own display and another one are there or not (by the seconds since the start);
    /// every move works. The moves and when they came, in tenths of a second.
    fn run(secs: u64, there: impl Fn(f64) -> (bool, bool)) -> Vec<(u64, Place)> {
        let mut w = Watch::default();
        let start = Instant::now();
        let (mut t, mut on, mut moves) = (start, Place::Home, Vec::new());
        while t - start < Duration::from_secs(secs) {
            let (home, other) = there((t - start).as_secs_f64());
            let here = match on {
                Place::Home => home,
                Place::Other => other,
                Place::Virtual => true,
            };
            let seen = Seen { on: here.then_some(on), home, real: home || other };
            if let Some(to) = w.look(seen, t) {
                moves.push(((t - start).as_millis() as u64 / 100, to));
                w.moved(to, true, t);
                on = to;
            }
            t += w.every();
        }
        moves
    }

    #[test]
    fn stays_put_while_nothing_changes() {
        assert_eq!(run(60, |_| (true, true)), []);
        // Another monitor coming and going is none of its business.
        assert_eq!(run(60, |t| (true, t as u64 % 10 < 5)), []);
        assert_eq!(Watch::default().every(), CALM);
    }

    #[test]
    fn a_blink_moves_nothing() {
        // Gone for less than a second: the capture picks it up again by itself.
        assert_eq!(run(20, |t| (!(5.0..5.8).contains(&t), true)), []);
        assert_eq!(run(20, |t| (!(5.0..6.8).contains(&t), false)), []);
    }

    #[test]
    fn to_another_monitor_and_back() {
        assert_eq!(run(30, |t| (!(5.0..15.0).contains(&t), true)), [(60, Place::Other), (170, Place::Home)]);
    }

    #[test]
    fn a_virtual_one_when_the_last_is_gone_and_back() {
        assert_eq!(run(30, |t| (!(5.0..15.0).contains(&t), false)), [(70, Place::Virtual), (170, Place::Home)]);
        // Another one turns up first.
        let moves = run(40, |t| (!(5.0..25.0).contains(&t), t >= 15.0));
        assert_eq!(moves, [(70, Place::Virtual), (170, Place::Other), (270, Place::Home)]);
    }

    /// Began with no monitor: the first one to turn up gets the picture, whichever it is.
    #[test]
    fn a_session_without_a_display_of_its_own() {
        let mut w = Watch::default();
        let t = Instant::now();
        assert_eq!(w.look(STAND_IN, t), None);
        let there = Seen { on: Some(Place::Virtual), home: false, real: true };
        assert_eq!(w.look(there, t), None);
        assert_eq!(w.every(), ALERT);
        assert_eq!(w.look(there, t + BACK), Some(Place::Other));
    }

    /// A monitor that comes on for a moment doesn't get the picture before it stays.
    #[test]
    fn returns_only_to_a_display_that_stays() {
        let mut w = Watch::default();
        let t = Instant::now();
        assert_eq!(w.look(HOME_BACK, t), None);
        assert_eq!(w.look(STAND_IN, t + Duration::from_millis(1500)), None);
        assert_eq!(w.look(HOME_BACK, t + Duration::from_millis(1900)), None);
        assert_eq!(w.look(HOME_BACK, t + Duration::from_millis(3000)), None);
        assert_eq!(w.look(HOME_BACK, t + Duration::from_millis(3900)), Some(Place::Home));
    }

    /// A loose cable: on for 10 s, off for 5 s, and so on.
    #[test]
    fn waits_longer_for_one_that_keeps_dropping_off() {
        let moves = run(120, |t| (t as u64 % 15 < 10, false));
        let back = moves.iter().filter(|m| m.1 == Place::Home).count();
        // Of 8 times it came back, the picture went there while the wait was under 10 s.
        assert_eq!(back, 3, "{moves:?}");
        // The next time, long after: at once again.
        let mut w = Watch { back: BACK_MAX, returned: Some(Instant::now()), ..Default::default() };
        w.look(ALL_ARE_GONE, Instant::now() + STEADY);
        assert_eq!(w.back, BACK);
    }

    #[test]
    fn a_move_that_fails_is_tried_again_less_and_less_often() {
        let mut w = Watch::default();
        let start = Instant::now();
        let (mut t, mut tries, mut told) = (start, Vec::new(), 0);
        while t - start < Duration::from_secs(120) {
            if let Some(to) = w.look(ALL_ARE_GONE, t) {
                assert_eq!(to, Place::Virtual);
                tries.push((t - start).as_secs());
                told += w.moved(to, false, t) as u32;
            }
            t += w.every();
        }
        assert_eq!(tries, [2, 5, 11, 23, 47, 77, 107]);
        assert_eq!(told, 1);
        // The monitor came back by itself: forgotten.
        w.look(ON_HOME, t);
        assert!(w.retry.is_none() && w.off.is_none());
    }

    /// No virtual one can be made, and the next try is a while off: a monitor that is there again
    /// doesn't wait for that.
    #[test]
    fn a_monitor_that_is_back_does_not_wait_for_the_next_try() {
        let mut w = Watch::default();
        let start = Instant::now();
        let at = |s: f64| start + Duration::from_secs_f64(s);
        for i in 0..40 {
            if w.look(ALL_ARE_GONE, at(i as f64 / 4.0)).is_some() {
                w.moved(Place::Virtual, false, at(i as f64 / 4.0));
            }
        }
        // Tried at 2 s and 5 s: again at 11 s.
        let back = Seen { on: None, home: true, real: true };
        assert_eq!(w.look(back, at(10.0)), None);
        assert_eq!(w.look(back, at(11.0)), Some(Place::Home));
        assert!(w.moved(Place::Home, false, at(11.0)), "the first failure of this kind");
    }
}
