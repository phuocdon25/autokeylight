//! Tells the confirmations of our own changes from a user's changes.
//!
//! GNOME announces every change with a percentage and a source, but Quick
//! Settings sets the same property as we do, so both carry the source "set
//! property". GNOME also repeats itself when a value is set again. Hence an
//! announcement alone does not prove that something changed. A change that
//! really happened is announced twice, independently: by GNOME on the session
//! bus, and by UPower, which did the hardware write, on the system bus.
//!
//! So if the level is where we left it, a value we have used ourselves counts
//! as a user's detour only when both services report it and neither report is
//! the confirmation of one of our own writes. The two buses are not ordered
//! relative to each other; either report may come first.

use std::{
    collections::{BTreeSet, VecDeque},
    time::Duration,
};

/// How long a confirmation is expected after a write. D-Bus does not lose
/// messages; this is for services that end before they send one.
const EXPECTED: Duration = Duration::from_secs(60);
/// Both reports of one change arrive within this time.
const TOGETHER: Duration = Duration::from_secs(1);

/// Confirmations still to come, oldest first. Each bus keeps their order.
#[derive(Debug, Default)]
struct Expected(VecDeque<(i32, Duration)>);

impl Expected {
    fn add(&mut self, percent: i32, now: Duration) {
        self.0.push_back((percent, now));
    }

    /// Whether `percent` confirms a write.
    fn take(&mut self, percent: i32, now: Duration) -> bool {
        self.0.retain(|(_, at)| now < *at + EXPECTED);
        let found = self.0.iter().position(|(value, _)| *value == percent);
        if let Some(index) = found {
            self.0.drain(..=index);
        }
        found.is_some()
    }
}

/// All levels are percentages, as GNOME expresses them.
#[derive(Debug, Default)]
pub struct Announcements {
    /// Every value ever set by us: a repeat may arrive at any time.
    written: BTreeSet<i32>,
    from_desktop: Expected,
    from_upower: Expected,
    /// The latest reports of a level other than the current one that do not
    /// confirm a write of ours.
    desktop_detour: Option<(i32, Duration)>,
    upower_detour: Option<(i32, Duration)>,
}

/// What is known about the hardware when an announcement is examined.
#[derive(Debug, Clone, Copy)]
pub struct Hardware {
    /// The current level.
    pub percent: i32,
    /// It differs from the level that was last accounted for.
    pub moved: bool,
}

impl Announcements {
    /// GNOME is about to be asked for `percent`.
    pub fn writing_desktop(&mut self, percent: i32, now: Duration) {
        self.written.insert(percent);
        self.from_desktop.add(percent, now);
    }

    pub fn desktop_failed(&mut self) {
        self.from_desktop.0.pop_back();
    }

    /// UPower is about to write, for us or for GNOME on our behalf.
    pub fn writing_upower(&mut self, percent: i32, now: Duration) {
        self.from_upower.add(percent, now);
    }

    pub fn upower_failed(&mut self) {
        self.from_upower.0.pop_back();
    }

    /// The keyboard is another one: nothing seen so far concerns it. Repeats
    /// of old values stay recognisable.
    pub fn new_device(&mut self) {
        *self = Self {
            written: std::mem::take(&mut self.written),
            ..Self::default()
        };
    }

    /// GNOME announced `percent`. Returns whether a user did it.
    pub fn from_desktop(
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
        let by_property = source == "set property";
        if by_property && self.from_desktop.take(percent, now) {
            return false;
        }
        if !self.written.contains(&percent) {
            return true;
        }
        if hardware.moved {
            // A repeat of ours does not match a level somebody else set.
            return !by_property || percent == hardware.percent;
        }
        if percent == hardware.percent {
            return false;
        }
        self.desktop_detour = Some((percent, now));
        !by_property || self.is_detour(now)
    }

    /// UPower announced that it wrote `percent`. Returns whether this
    /// completes the evidence for a user's detour.
    pub fn from_upower(&mut self, percent: i32, hardware: Hardware, now: Duration) -> bool {
        if self.from_upower.take(percent, now) || percent == hardware.percent {
            return false;
        }
        self.upower_detour = Some((percent, now));
        self.is_detour(now)
    }

    fn is_detour(&mut self, now: Duration) -> bool {
        let (Some(desktop), Some(upower)) = (self.desktop_detour, self.upower_detour) else {
            return false;
        };
        let recent = |at: Duration| now < at + TOGETHER;
        let detour = desktop.0 == upower.0 && recent(desktop.1) && recent(upower.1);
        if detour {
            self.desktop_detour = None;
            self.upower_detour = None;
        }
        detour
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

    fn write(a: &mut Announcements, percent: i32, now: Duration) {
        a.writing_desktop(percent, now);
        a.writing_upower(percent, now);
    }

    /// 0, 100 and 50 were set and confirmed; 50 is current.
    fn used() -> Announcements {
        let mut a = Announcements::default();
        for percent in [0, 100, 50] {
            write(&mut a, percent, at(0));
            assert!(!a.from_upower(percent, still(percent), at(0)));
            assert!(!a.from_desktop(percent, SET, still(percent), at(0)));
        }
        a
    }

    #[test]
    fn repeats_are_not_choices_alone_or_together() {
        let mut a = used();
        for time in [1, 2, 100] {
            for percent in [0, 50, 100, 50, 50] {
                assert!(!a.from_desktop(percent, SET, still(50), at(time)));
            }
        }
        assert!(!a.from_desktop(50, SET, moved(0), at(300)));
    }

    #[test]
    fn repeats_from_upower_alone_are_not_choices() {
        let mut a = used();
        for percent in [0, 50, 100] {
            assert!(!a.from_upower(percent, still(50), at(5)));
        }
    }

    #[test]
    fn late_confirmations_are_not_a_detour() {
        let mut a = Announcements::default();
        write(&mut a, 50, at(0));
        write(&mut a, 100, at(10));
        for percent in [50, 100] {
            assert!(!a.from_upower(percent, still(100), at(50)));
        }
        for percent in [50, 100] {
            assert!(!a.from_desktop(percent, SET, still(100), at(50)));
        }
    }

    #[test]
    fn late_confirmation_and_repeat_together_are_not_a_detour() {
        let mut a = Announcements::default();
        write(&mut a, 50, at(0));
        write(&mut a, 100, at(10));
        for percent in [50, 100] {
            assert!(!a.from_desktop(percent, SET, still(100), at(10)));
        }
        assert!(!a.from_desktop(50, SET, still(100), at(20)), "repeat");
        assert!(!a.from_upower(50, still(100), at(20)), "late");
    }

    #[test]
    fn detour_is_a_choice_in_any_order_of_the_buses() {
        let mut a = used();
        assert!(!a.from_upower(0, still(50), at(9)));
        assert!(!a.from_upower(50, still(50), at(9)));
        assert!(a.from_desktop(0, SET, still(50), at(9)));

        let mut a = used();
        assert!(!a.from_desktop(0, SET, still(50), at(9)));
        assert!(!a.from_desktop(50, SET, still(50), at(9)));
        assert!(a.from_upower(0, still(50), at(9)));
    }

    #[test]
    fn unrelated_reports_are_not_a_detour() {
        let mut a = used();
        assert!(!a.from_upower(0, still(50), at(9)));
        assert!(!a.from_desktop(100, SET, still(50), at(9)), "other level");
        assert!(!a.from_desktop(0, SET, still(50), at(20)), "other time");
    }

    #[test]
    fn user_changes_are_choices() {
        let mut a = Announcements::default();
        write(&mut a, 50, at(0));
        assert!(a.from_desktop(100, SET, still(50), at(9)), "never ours");
        assert!(used().from_desktop(0, SET, moved(0), at(9)));
        assert!(used().from_desktop(0, "Toggle", moved(100), at(9)));
        assert!(used().from_desktop(50, "StepUp", still(50), at(9)));
        assert!(used().from_desktop(0, "internal", still(50), at(9)));
    }

    #[test]
    fn failed_writes_expect_nothing() {
        let mut a = used();
        write(&mut a, 0, at(5));
        a.desktop_failed();
        a.upower_failed();
        assert!(!a.from_upower(0, still(50), at(6)));
        assert!(a.from_desktop(0, SET, still(50), at(6)));
    }
}
