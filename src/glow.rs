//! Compensation for keyboard light that reaches the ambient light sensor.
//!
//! Every automatic brightness change is a small experiment: if the keyboard
//! itself lights the sensor, the reading steps up when the keys get brighter
//! and steps down when they get darker, each time after the same delay. One
//! step alone could be a coincidence (someone switched a lamp on), so a level
//! is only compensated once *both* directions were seen with a similar delay,
//! and only by the smaller of the two steps. That costs one extra on/off cycle.
//!
//! A step is measured up to the next change or for [`RESPONSE`], whichever
//! comes first. It therefore does not matter how the stability time relates to
//! the delay of the sensor: a feedback loop only ever changes the level
//! *because* the step has arrived. Feedback that cannot be learned, being
//! slower or stronger than allowed here, is damped by the engine instead.
//!
//! The idea of learning the glow from a dark reading that directly follows
//! switching off comes from kb-autolight (MIT); this is a new implementation.

use std::{collections::BTreeMap, time::Duration};

/// The slowest sensor response that can be attributed to the keyboard.
pub const RESPONSE: Duration = Duration::from_secs(10);
/// Allowed difference between the delays of both directions. Sensors are read
/// about once per second.
const DELAY_TOLERANCE: Duration = Duration::from_millis(1500);
/// A keyboard does not add more than this. Larger steps are room light.
const MAX_STEP: f64 = 150.0;

#[derive(Debug, Clone, Copy)]
struct Step {
    lux: f64,
    delay: Duration,
}

#[derive(Debug, Clone, Copy, Default)]
struct Steps {
    up: Option<Step>,
    down: Option<Step>,
}

/// A change whose effect on the sensor is being measured.
#[derive(Debug, Clone)]
struct Sample {
    from: u32,
    to: u32,
    before: f64,
    since: Duration,
    readings: Vec<(Duration, f64)>,
}

#[derive(Debug, Clone, Default)]
pub struct Glow {
    levels: BTreeMap<u32, Steps>,
    sample: Option<Sample>,
    changed_at: Option<Duration>,
    /// Until then the reading may still contain the light of the old level.
    transition: Option<(u32, Duration)>,
}

impl Glow {
    /// Lux the keyboard is believed to add to the reading at `level`.
    pub fn estimate(&self, level: u32) -> f64 {
        self.learned(level).map_or(0.0, |step| step.lux)
    }

    fn learned(&self, level: u32) -> Option<Step> {
        let Steps { up, down } = self.levels.get(&level)?;
        let (up, down) = ((*up)?, (*down)?);
        (up.delay.abs_diff(down.delay) <= DELAY_TOLERANCE).then(|| Step {
            lux: up.lux.min(down.lux),
            delay: up.delay.max(down.delay),
        })
    }

    /// The old level, while its light may still be in the reading.
    pub fn transition(&self) -> Option<(u32, Duration)> {
        self.transition
    }

    /// An automatic change was applied while the sensor read `lux`.
    pub fn changed(&mut self, from: u32, to: u32, lux: f64, now: Duration) {
        self.finish_sample();
        self.level_moved(from, to, now);
        self.sample = Some(Sample {
            from,
            to,
            before: lux,
            since: now,
            readings: Vec::new(),
        });
    }

    /// The level changed for another reason. The open sample is meaningless,
    /// but the light of the known levels still arrives late.
    pub fn disturbed(&mut self, from: u32, to: u32, now: Duration) {
        self.sample = None;
        if from != to {
            self.level_moved(from, to, now);
        }
    }

    fn level_moved(&mut self, from: u32, to: u32, now: Duration) {
        self.changed_at = Some(now);
        self.transition = [from, to]
            .into_iter()
            .filter_map(|level| self.learned(level))
            .map(|step| step.delay)
            .max()
            .map(|delay| (from, now + delay + DELAY_TOLERANCE));
    }

    /// Readings stop for a while.
    pub fn interrupt(&mut self) {
        self.sample = None;
    }

    pub fn reading(&mut self, level: u32, lux: f64, now: Duration) {
        self.settle(now);
        if let Some(sample) = &mut self.sample {
            if sample.readings.last().is_none_or(|last| last.1 != lux) {
                sample.readings.push((now, lux));
            }
        } else if self.changed_at.is_none_or(|at| now >= at + RESPONSE)
            && let Some(steps) = self.levels.get_mut(&level)
        {
            // The keyboard cannot contribute more than the whole reading.
            for step in [&mut steps.up, &mut steps.down].into_iter().flatten() {
                step.lux = step.lux.min(lux);
            }
        }
    }

    /// Ends whatever is over at `now`.
    pub fn settle(&mut self, now: Duration) {
        self.transition.take_if(|(_, until)| now >= *until);
        if (self.sample.as_ref()).is_some_and(|sample| now >= sample.since + RESPONSE) {
            self.finish_sample();
        }
    }

    fn finish_sample(&mut self) {
        let Some(sample) = self.sample.take() else {
            return;
        };
        let rising = sample.to > sample.from;
        let sign = if rising { 1.0 } else { -1.0 };
        let change = |lux: f64| ((lux - sample.before) * sign).max(0.0);
        let total = sample.readings.last().map_or(0.0, |last| change(last.1));
        let arrived = (sample.readings.iter())
            .find(|(_, lux)| change(*lux) >= total / 2.0)
            .map_or(sample.since, |(at, _)| *at);
        let (low, high) = if rising {
            (sample.from, sample.to)
        } else {
            (sample.to, sample.from)
        };
        let step = Step {
            lux: if total <= MAX_STEP {
                self.estimate(low) + total
            } else {
                0.0
            },
            delay: arrived.saturating_sub(sample.since),
        };
        let steps = self.levels.entry(high).or_default();
        *(if rising {
            &mut steps.up
        } else {
            &mut steps.down
        }) = Some(step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: f64) -> Duration {
        Duration::from_secs_f64(seconds)
    }

    /// The level changes at `start` and the reading `delay` seconds later.
    fn step(glow: &mut Glow, levels: (u32, u32), lux: (f64, f64), start: f64, delay: f64) {
        glow.changed(levels.0, levels.1, lux.0, at(start));
        glow.reading(levels.1, lux.1, at(start + delay));
        glow.settle(at(start) + RESPONSE);
    }

    #[test]
    fn needs_both_directions_and_takes_the_smaller() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (10.0, 65.0), 0.0, 1.0);
        assert_eq!(glow.estimate(2), 0.0);
        step(&mut glow, (2, 0), (65.0, 12.0), 20.0, 1.0);
        assert_eq!(glow.estimate(2), 53.0);
    }

    #[test]
    fn lamp_switched_on_with_the_keyboard_is_not_glow() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (10.0, 100.0), 0.0, 1.0);
        step(&mut glow, (2, 0), (100.0, 100.0), 20.0, 1.0);
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn different_delays_are_a_coincidence() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (10.0, 65.0), 0.0, 1.0);
        step(&mut glow, (2, 0), (65.0, 10.0), 20.0, 6.0);
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn implausibly_large_steps_are_not_glow() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (2.0, 300.0), 0.0, 1.0);
        step(&mut glow, (2, 0), (300.0, 2.0), 20.0, 1.0);
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn the_next_change_ends_the_measurement() {
        let mut glow = Glow::default();
        glow.changed(0, 2, 10.0, at(0.0));
        glow.reading(2, 65.0, at(0.1));
        glow.changed(2, 0, 65.0, at(1.1));
        glow.reading(0, 10.0, at(1.2));
        glow.changed(0, 2, 10.0, at(2.2));
        assert_eq!(glow.estimate(2), 55.0);
        assert_eq!(glow.transition().map(|t| t.0), Some(0));
        glow.settle(at(4.0));
        assert_eq!(glow.transition(), None);
    }

    #[test]
    fn a_reading_below_the_estimate_corrects_it() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 1), (10.0, 60.0), 0.0, 1.0);
        step(&mut glow, (1, 0), (60.0, 10.0), 20.0, 1.0);
        assert_eq!(glow.estimate(1), 50.0);
        glow.reading(1, 20.0, at(60.0));
        assert_eq!(glow.estimate(1), 20.0);
    }

    #[test]
    fn manual_change_discards_the_sample() {
        let mut glow = Glow::default();
        glow.changed(0, 2, 10.0, at(0.0));
        glow.disturbed(2, 0, at(0.5));
        glow.reading(0, 65.0, at(1.0));
        glow.settle(at(20.0));
        assert!(glow.levels.is_empty());
    }
}
