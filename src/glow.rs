//! Compensation for keyboard light that reaches the ambient light sensor.
//!
//! Every automatic brightness change is a small experiment: if the keyboard
//! itself lights the sensor, the reading steps up when the keys get brighter
//! and steps down when they get darker. One step alone could be a coincidence
//! (someone switched a lamp on), so a level is only compensated once *both*
//! directions were seen, and only by the smaller of the two steps. That costs
//! at most one extra on/off cycle per level and cannot be triggered by a room
//! light that is simply switched on.
//!
//! The idea of learning the glow from a dark reading that directly follows
//! switching off comes from kb-autolight (MIT); this is a new implementation.

use std::{collections::BTreeMap, time::Duration};

/// How long after a change the sensor may take to reflect it.
pub const SETTLE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, Default)]
struct Steps {
    up: Option<f64>,
    down: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    from: u32,
    to: u32,
    before: f64,
    latest: f64,
    until: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct Glow {
    levels: BTreeMap<u32, Steps>,
    sample: Option<Sample>,
}

impl Glow {
    /// Lux the keyboard is believed to add to the reading at `level`.
    pub fn estimate(&self, level: u32) -> f64 {
        match self.levels.get(&level) {
            Some(Steps {
                up: Some(up),
                down: Some(down),
            }) => up.min(*down),
            _ => 0.0,
        }
    }

    /// An automatic change was applied while the sensor read `lux`.
    pub fn changed(&mut self, from: u32, to: u32, lux: f64, now: Duration) {
        self.sample = (from != to).then_some(Sample {
            from,
            to,
            before: lux,
            latest: lux,
            until: now + SETTLE,
        });
    }

    /// The level changed for another reason; an open sample is meaningless.
    pub fn interrupt(&mut self) {
        self.sample = None;
    }

    pub fn reading(&mut self, level: u32, lux: f64, now: Duration) {
        self.settle(now);
        if let Some(sample) = &mut self.sample {
            sample.latest = lux;
        } else if let Some(steps) = self.levels.get_mut(&level) {
            // The keyboard cannot contribute more than the whole reading.
            steps.up = steps.up.map(|step| step.min(lux));
            steps.down = steps.down.map(|step| step.min(lux));
        }
    }

    /// Closes the open sample once its window has passed.
    pub fn settle(&mut self, now: Duration) {
        let Some(sample) = self.sample.take_if(|sample| now >= sample.until) else {
            return;
        };
        let step = sample.latest - sample.before;
        if sample.to > sample.from {
            let glow = self.estimate(sample.from) + step.max(0.0);
            self.levels.entry(sample.to).or_default().up = Some(glow);
        } else {
            let glow = self.estimate(sample.to) + (-step).max(0.0);
            self.levels.entry(sample.from).or_default().down = Some(glow);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn step(glow: &mut Glow, from: u32, to: u32, before: f64, after: f64, start: u64) {
        glow.changed(from, to, before, at(start));
        glow.reading(to, after, at(start + 1));
        glow.settle(at(start + 3));
    }

    #[test]
    fn needs_both_directions_and_takes_the_smaller() {
        let mut glow = Glow::default();
        step(&mut glow, 0, 2, 10.0, 65.0, 0);
        assert_eq!(glow.estimate(2), 0.0);
        step(&mut glow, 2, 0, 65.0, 12.0, 10);
        assert_eq!(glow.estimate(2), 53.0);
    }

    #[test]
    fn lamp_switched_on_with_the_keyboard_is_not_glow() {
        let mut glow = Glow::default();
        step(&mut glow, 0, 2, 10.0, 200.0, 0);
        step(&mut glow, 2, 0, 200.0, 200.0, 10);
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn a_reading_below_the_estimate_corrects_it() {
        let mut glow = Glow::default();
        step(&mut glow, 0, 1, 10.0, 60.0, 0);
        step(&mut glow, 1, 0, 60.0, 10.0, 10);
        assert_eq!(glow.estimate(1), 50.0);
        glow.reading(1, 20.0, at(30));
        assert_eq!(glow.estimate(1), 20.0);
    }

    #[test]
    fn manual_change_discards_the_sample() {
        let mut glow = Glow::default();
        glow.changed(0, 2, 10.0, at(0));
        glow.interrupt();
        glow.reading(0, 65.0, at(1));
        glow.settle(at(5));
        assert!(glow.levels.is_empty());
    }
}
