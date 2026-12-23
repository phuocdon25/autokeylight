//! Tells GNOME's confirmations of our own changes from a user's changes.
//!
//! GNOME announces every change with a percentage and a source, but the
//! property we set is also the one Quick Settings sets, so both carry the
//! source "set property". A choice must not be missed, even if the user is
//! back at the old level before we look; and a confirmation must not become a
//! choice, even if it is late or repeated.

use std::{
    collections::{BTreeSet, VecDeque},
    time::Duration,
};

/// How long a confirmation is expected after a write.
const EXPECTED: Duration = Duration::from_secs(10);
/// Leaving a level and returning to it within this time belongs together.
const EXCURSION: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
pub struct Announcements {
    /// Every percentage ever set by us: a repeat may arrive at any time.
    written: BTreeSet<i32>,
    /// Confirmations still to come. D-Bus keeps them in order.
    expected: VecDeque<(i32, Duration)>,
    /// An unexplained announcement of a level that is not the current one.
    excursion: Option<Duration>,
}

/// What is known about the hardware when an announcement is examined.
#[derive(Debug, Clone, Copy)]
pub struct Hardware {
    /// The current level, as GNOME would express it.
    pub percent: i32,
    /// It differs from the level that was last accounted for.
    pub moved: bool,
}

impl Announcements {
    pub fn writing(&mut self, percent: i32, now: Duration) {
        self.written.insert(percent);
        self.expected.push_back((percent, now));
    }

    /// The write failed, so nothing will be announced.
    pub fn write_failed(&mut self) {
        self.expected.pop_back();
    }

    pub fn is_user(
        &mut self,
        percent: i32,
        source: &str,
        hardware: Hardware,
        now: Duration,
    ) -> bool {
        // Keyboard shortcuts. "Toggle" always claims 0 %.
        if matches!(source, "StepUp" | "StepDown" | "Toggle") {
            return true;
        }
        let ours = self.written.contains(&percent);
        let by_property = source == "set property";
        if by_property {
            self.expected.retain(|(_, at)| now < *at + EXPECTED);
            if let Some(index) = self.expected.iter().position(|e| e.0 == percent) {
                self.expected.drain(..=index);
                return false;
            }
        }
        if !ours {
            return true;
        }
        if hardware.moved {
            // A repeat of ours does not match a level somebody else set.
            return !by_property || percent == hardware.percent;
        }
        if percent != hardware.percent {
            // Our own older level, although the hardware did not move: a
            // repeat, or the first half of a quick change back and forth.
            self.excursion = Some(now);
            return !by_property;
        }
        self.excursion.take().is_some_and(|at| now < at + EXCURSION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SET: &str = "set property";

    fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn still(percent: i32) -> Hardware {
        Hardware {
            percent,
            moved: false,
        }
    }

    fn moved(percent: i32) -> Hardware {
        Hardware {
            percent,
            moved: true,
        }
    }

    /// Both 0 and 50 were set and confirmed.
    fn used() -> Announcements {
        let mut a = Announcements::default();
        for percent in [0, 50] {
            a.writing(percent, at(0));
            assert!(!a.is_user(percent, SET, still(percent), at(0)));
        }
        a
    }

    #[test]
    fn repeats_are_not_choices() {
        let mut a = used();
        for time in [1, 2, 100] {
            assert!(!a.is_user(50, SET, still(50), at(time)));
        }
        assert!(!a.is_user(0, SET, still(50), at(200)));
        assert!(!a.is_user(50, SET, still(50), at(205)));
        assert!(!a.is_user(50, SET, moved(0), at(300)));
    }

    #[test]
    fn late_confirmations_in_order_are_not_an_excursion() {
        let mut a = Announcements::default();
        a.writing(50, at(0));
        a.writing(100, at(1));
        assert!(!a.is_user(50, SET, still(100), at(2)));
        assert!(!a.is_user(100, SET, still(100), at(2)));
    }

    #[test]
    fn user_changes_are_choices() {
        assert!(used().is_user(100, SET, still(50), at(9)), "never ours");
        assert!(used().is_user(0, SET, moved(0), at(9)), "matches hardware");
        assert!(used().is_user(0, "Toggle", moved(100), at(9)));
        assert!(used().is_user(50, "StepUp", still(50), at(9)));
        assert!(used().is_user(0, "internal", still(50), at(9)));
    }

    #[test]
    fn leaving_and_returning_is_a_choice() {
        let mut a = used();
        a.is_user(0, SET, still(50), at(9));
        assert!(a.is_user(50, SET, still(50), at(9)));
    }

    #[test]
    fn failed_writes_expect_nothing() {
        let mut a = used();
        a.writing(0, at(5));
        a.write_failed();
        assert!(a.is_user(0, SET, moved(0), at(6)));
    }
}
