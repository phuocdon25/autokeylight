//! Compensation for keyboard light that reaches the ambient light sensor.
//!
//! Every automatic brightness change is a small experiment: if the keyboard
//! itself lights the sensor, the reading steps up when the keys get brighter
//! and steps down when they get darker, each time after the same delay. A
//! level is compensated once *both* directions were seen, and by the smaller
//! of the two steps. That ends a feedback loop after one extra on/off cycle.
//!
//! Room light that happens to be switched with the same timing looks exactly
//! alike. The two are told apart in three ways:
//!
//! - A step that follows within [`FAST`] is the keyboard: nobody switches a
//!   lamp that quickly after the keys, twice in a row.
//! - Any other estimate is *provisional*. It must keep predicting: once the
//!   keys are lit, the light has to arrive on time, or the estimate goes.
//! - If it does arrive, the engine switches off once more to see whether the
//!   light goes away with the keys. Only then is the estimate trusted.
//!
//! The idea of learning the glow from a dark reading that directly follows
//! switching off comes from kb-autolight (MIT); this is a new implementation.

use std::{collections::BTreeMap, time::Duration};

/// The slowest sensor response that can be attributed to the keyboard.
pub const RESPONSE: Duration = Duration::from_secs(120);
/// Faster than a person reacts. Trusted without a further experiment.
const FAST: Duration = Duration::from_millis(800);
/// Delays that differ by less, or by a fifth, are the same. Sensors are read
/// about once per second.
const TOLERANCE: Duration = Duration::from_millis(1500);
/// More than keyboards usually add; needs a fast response and an experiment.
const LARGE: f64 = 150.0;
/// So many matching steps in a row are a loop even if the delays vary.
const ROUNDS: u32 = 3;

#[derive(Debug, Clone, Copy)]
struct Step {
    lux: f64,
    /// Until half of it had arrived; compared between steps.
    delay: Duration,
    /// Until nearly all of it had arrived.
    complete: Duration,
}

/// Light the keyboard is believed to add, and when it shows up.
#[derive(Debug, Clone, Copy)]
struct Estimate {
    lux: f64,
    earliest: Duration,
    /// By then, nearly all of the light has arrived.
    latest: Duration,
    provisional: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct Level {
    up: Option<Step>,
    down: Option<Step>,
    /// Consecutive steps of about the same size, and their longest delay.
    rounds: u32,
    slowest: Duration,
    trusted: Option<Estimate>,
}

impl Level {
    fn estimate(&self) -> Option<Estimate> {
        match (self.trusted, self.measured()) {
            // Only a clearly larger measurement questions what is known.
            (Some(trusted), Some(new)) if new.lux > trusted.lux * 1.25 => Some(new),
            (Some(trusted), _) => Some(trusted),
            (None, new) => new,
        }
    }

    fn measured(&self) -> Option<Estimate> {
        let (up, down) = (self.up?, self.down?);
        let lux = up.lux.min(down.lux);
        let (first, last) = (up.delay.min(down.delay), up.delay.max(down.delay));
        let fast = last < FAST;
        let complete = up.complete.max(down.complete);
        if last - first <= tolerance(last) && (fast || lux <= LARGE) {
            Some(Estimate {
                lux,
                earliest: first.saturating_sub(tolerance(last)),
                latest: complete + tolerance(complete),
                provisional: !fast || lux > LARGE,
            })
        } else if self.rounds >= ROUNDS && lux <= LARGE {
            Some(Estimate {
                lux,
                earliest: Duration::ZERO,
                latest: self.slowest + tolerance(self.slowest),
                provisional: true,
            })
        } else {
            None
        }
    }

    fn record(&mut self, rising: bool, step: Step) {
        let (this, other) = if rising {
            (&mut self.up, &self.down)
        } else {
            (&mut self.down, &self.up)
        };
        *this = Some(step);
        let similar = other.is_some_and(|other| {
            let larger = other.lux.max(step.lux);
            larger >= 1.0 && (other.lux - step.lux).abs() <= larger * 0.5
        });
        if similar {
            self.rounds += 1;
            self.slowest = self.slowest.max(step.complete);
        } else {
            self.rounds = 0;
            self.slowest = step.complete;
        }
    }

    /// Drops everything that is not trusted.
    fn refute(&mut self) {
        *self = Self {
            trusted: self.trusted,
            ..Self::default()
        };
    }
}

fn tolerance(delay: Duration) -> Duration {
    TOLERANCE.max(delay / 5)
}

/// A change whose effect on the sensor is being measured.
#[derive(Debug, Clone)]
struct Sample {
    from: u32,
    to: u32,
    before: f64,
    since: Duration,
    readings: Vec<(Duration, f64)>,
    /// The estimate that this change is meant to verify.
    verifies: Option<Estimate>,
}

impl Sample {
    /// How far `lux` is from the start, in the direction of the change.
    fn step(&self, lux: f64) -> f64 {
        let step = lux - self.before;
        (if self.to > self.from { step } else { -step }).max(0.0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Glow {
    levels: BTreeMap<u32, Level>,
    sample: Option<Sample>,
    changed_at: Option<Duration>,
    /// Until then the reading may still contain the light of the old level.
    transition: Option<(u32, Duration)>,
}

impl Glow {
    /// Lux the keyboard is believed to add to the reading at `level`.
    pub fn estimate(&self, level: u32) -> f64 {
        self.known(level).map_or(0.0, |estimate| estimate.lux)
    }

    /// Whether the estimate for `level` still has to be verified.
    pub fn provisional(&self, level: u32) -> bool {
        self.known(level)
            .is_some_and(|estimate| estimate.provisional)
    }

    fn known(&self, level: u32) -> Option<Estimate> {
        self.levels.get(&level)?.estimate()
    }

    /// The old level, while its light may still be in the reading.
    pub fn transition(&self) -> Option<(u32, Duration)> {
        self.transition
    }

    /// An automatic change was applied while the sensor read `lux`.
    pub fn changed(&mut self, from: u32, to: u32, lux: f64, verify: bool, now: Duration) {
        self.finish_sample();
        let verifies = self.known(from).filter(|_| verify);
        self.level_moved(from, to, now);
        self.sample = Some(Sample {
            from,
            to,
            before: lux,
            since: now,
            readings: Vec::new(),
            verifies,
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
            .filter_map(|level| self.known(level))
            .map(|estimate| estimate.latest)
            .max()
            .map(|latest| (from, now + latest));
    }

    /// Readings stop for a while.
    pub fn interrupt(&mut self) {
        self.sample = None;
    }

    pub fn reading(&mut self, level: u32, lux: f64, now: Duration) {
        self.settle(now);
        if let Some(sample) = &mut self.sample
            && sample.readings.last().is_none_or(|last| last.1 != lux)
        {
            sample.readings.push((now, lux));
        }
        let Some(estimate) = self.known(level) else {
            return;
        };
        let lit_for = self.changed_at.map_or(RESPONSE, |at| now - at);
        let early = lit_for < estimate.earliest
            && self.sample.as_ref().is_some_and(|sample| {
                sample.to == level
                    && sample.to > sample.from
                    && sample.step(lux) > estimate.lux / 2.0
            });
        let entry = self.levels.entry(level).or_default();
        if early && estimate.provisional {
            // Something else lit the sensor before the keyboard could.
            entry.refute();
        } else if lit_for >= 2 * estimate.latest && lux < estimate.lux {
            // The keyboard cannot contribute more than the whole reading.
            if lux < estimate.lux / 2.0 {
                *entry = Level::default();
            } else {
                for step in [&mut entry.up, &mut entry.down].into_iter().flatten() {
                    step.lux = step.lux.min(lux);
                }
                if let Some(trusted) = &mut entry.trusted {
                    trusted.lux = trusted.lux.min(lux);
                }
            }
        }
    }

    /// Ends whatever is over at `now`.
    pub fn settle(&mut self, now: Duration) {
        self.transition.take_if(|(_, until)| now >= *until);
        let over = self.sample.as_ref().is_some_and(|sample| {
            // A gradual sensor may need longer than the first half of the step.
            let enough = sample
                .verifies
                .map_or(RESPONSE, |estimate| 2 * estimate.latest);
            now >= sample.since + enough
        });
        if over {
            self.finish_sample();
        }
    }

    fn finish_sample(&mut self) {
        let Some(sample) = self.sample.take() else {
            return;
        };
        let rising = sample.to > sample.from;
        let total = sample
            .readings
            .last()
            .map_or(0.0, |last| sample.step(last.1));
        // Measured from the last reading that still fell short, so that noise
        // on the way does not count as an arrival.
        let arrival = |share: f64| {
            let short = |&(_, lux): &(Duration, f64)| sample.step(lux) < total * share;
            let first = sample.readings.iter().rposition(short).map_or(0, |i| i + 1);
            (sample.readings.get(first)).map_or(Duration::ZERO, |(at, _)| *at - sample.since)
        };
        let (low, high) = (sample.from.min(sample.to), sample.from.max(sample.to));
        let step = Step {
            lux: self.estimate(low) + total,
            delay: arrival(0.5),
            complete: arrival(0.9),
        };
        let level = self.levels.entry(high).or_default();
        if let Some(expected) = sample.verifies {
            let confirmed = step.lux >= expected.lux * 0.6 && step.delay >= expected.earliest;
            if !confirmed {
                return level.refute();
            }
            level.trusted = Some(Estimate {
                lux: expected.lux.min(step.lux),
                provisional: false,
                ..expected
            });
        }
        level.record(rising, step);
        if let Some(estimate) = level.measured().filter(|e| !e.provisional && e.lux > 0.0) {
            level.trusted = Some(estimate);
        }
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
        glow.changed(levels.0, levels.1, lux.0, false, at(start));
        glow.reading(levels.1, lux.1, at(start + delay));
        glow.settle(at(start) + RESPONSE);
    }

    /// Level 2 adds 55 lux, seen `delay` seconds late.
    fn learned(delay: f64) -> Glow {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (10.0, 65.0), 0.0, delay);
        step(&mut glow, (2, 0), (65.0, 10.0), 200.0, delay);
        assert_eq!(glow.estimate(2), 55.0);
        glow
    }

    #[test]
    fn needs_both_directions_and_takes_the_smaller() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (10.0, 65.0), 0.0, 1.0);
        assert_eq!(glow.estimate(2), 0.0);
        step(&mut glow, (2, 0), (65.0, 12.0), 200.0, 1.0);
        assert_eq!(glow.estimate(2), 53.0);
    }

    #[test]
    fn lamp_switched_on_with_the_keyboard_is_not_glow() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (10.0, 100.0), 0.0, 1.0);
        step(&mut glow, (2, 0), (100.0, 100.0), 200.0, 1.0);
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn different_delays_are_a_coincidence() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (10.0, 65.0), 0.0, 1.0);
        step(&mut glow, (2, 0), (65.0, 10.0), 200.0, 6.0);
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn implausibly_large_steps_are_not_glow() {
        let mut glow = Glow::default();
        step(&mut glow, (0, 2), (2.0, 300.0), 0.0, 1.0);
        step(&mut glow, (2, 0), (300.0, 2.0), 200.0, 1.0);
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn only_a_fast_response_is_trusted_at_once() {
        assert!(!learned(0.2).provisional(2));
        assert!(learned(3.0).provisional(2));
    }

    #[test]
    fn the_next_change_ends_the_measurement() {
        let mut glow = Glow::default();
        glow.changed(0, 2, 10.0, false, at(0.0));
        glow.reading(2, 65.0, at(0.1));
        glow.changed(2, 0, 65.0, false, at(1.1));
        glow.reading(0, 10.0, at(1.2));
        glow.changed(0, 2, 10.0, false, at(2.2));
        assert_eq!(glow.estimate(2), 55.0);
        assert_eq!(glow.transition().map(|t| t.0), Some(0));
        glow.settle(at(4.0));
        assert_eq!(glow.transition(), None);
    }

    #[test]
    fn a_reading_below_the_estimate_corrects_it() {
        let mut glow = learned(1.0);
        glow.changed(0, 2, 10.0, false, at(400.0));
        glow.reading(2, 40.0, at(401.0));
        assert_eq!(glow.estimate(2), 55.0, "light may still be on its way");
        glow.reading(2, 40.0, at(460.0));
        assert_eq!(glow.estimate(2), 40.0);
        glow.reading(2, 5.0, at(470.0));
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn light_that_comes_too_early_refutes_a_provisional_estimate() {
        let mut glow = learned(10.0);
        glow.changed(0, 2, 10.0, false, at(400.0));
        glow.reading(2, 65.0, at(403.0));
        assert_eq!(glow.estimate(2), 0.0);
    }

    #[test]
    fn an_experiment_decides_about_a_provisional_estimate() {
        for (after, estimate) in [(10.0, 55.0), (65.0, 0.0), (45.0, 0.0)] {
            let mut glow = learned(10.0);
            glow.changed(2, 0, 65.0, true, at(400.0));
            glow.reading(0, after, at(410.0));
            glow.settle(at(440.0));
            assert_eq!(glow.estimate(2), estimate);
            assert!(!glow.provisional(2));
        }
    }

    #[test]
    fn varying_delays_are_accepted_after_many_rounds() {
        let mut glow = Glow::default();
        for round in 0..2 {
            let start = 400.0 * round as f64;
            assert_eq!(glow.estimate(2), 0.0, "round {round}");
            step(&mut glow, (0, 2), (10.0, 65.0), start, 5.0);
            step(&mut glow, (2, 0), (65.0, 10.0), start + 200.0, 30.0);
        }
        assert_eq!(glow.estimate(2), 55.0);
        assert!(glow.provisional(2));
    }

    #[test]
    fn manual_change_discards_the_sample() {
        let mut glow = Glow::default();
        glow.changed(0, 2, 10.0, false, at(0.0));
        glow.disturbed(2, 0, at(0.5));
        glow.reading(0, 65.0, at(1.0));
        glow.settle(at(200.0));
        assert!(glow.levels.is_empty());
    }
}
