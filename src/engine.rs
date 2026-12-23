//! Brightness decisions. Pure state machine: no I/O, and time is an argument.

use crate::{config::Config, fault::Backoff, glow::Glow};
use std::time::Duration;

/// Turning brighter this soon after turning darker, on top of the stability
/// time, suggests a feedback loop.
const REVERSAL: Duration = Duration::from_secs(60);
/// Reversals in a row that are still taken for real changes of the light.
const FREE_REVERSALS: u32 = 2;
/// Extra time before turning darker, doubled with every further reversal.
const FIRST_DAMPING: Duration = Duration::from_secs(30);
const MAX_DAMPING: Duration = Duration::from_secs(600);

/// A reading older than this without confirmation is stale.
pub const MAX_READING_AGE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Off,
    Half,
    Maximum,
}

impl Target {
    pub fn level(self, max: u32) -> u32 {
        match self {
            Self::Off => 0,
            Self::Half => max.div_ceil(2).max(1),
            Self::Maximum => max,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Half => "half",
            Self::Maximum => "maximum",
        }
    }
}

/// The automatic target a manual choice was made against. The choice stands
/// until a different target is stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Basis {
    /// No valid reading yet: the first target seen becomes the basis.
    Unknown,
    /// Chosen in the hold band before any target existed: any target differs.
    Hold,
    Target(Target),
}

#[derive(Debug, Clone, Copy)]
struct Reading {
    lux: f64,
    at: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    target: Target,
    since: Duration,
}

/// Conditions under which nothing may be written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gates {
    pub paused: bool,
    pub asleep: bool,
    pub inactive: bool,
    /// GNOME dimmed the keyboard because the user is idle.
    pub dimmed: bool,
    /// The screen is locked or blank.
    pub locked: bool,
    /// An outside change is not yet attributed to the user or to idle dimming.
    pub unclassified: bool,
}

impl Gates {
    fn closed(self) -> bool {
        self != Self::default()
    }
}

#[derive(Debug)]
pub struct Engine {
    config: Config,
    gates: Gates,
    keyboard: Option<(u32, u32)>,
    reading: Option<Reading>,
    /// Last automatic target that was reached. Drives hysteresis.
    automatic: Option<Target>,
    manual: Option<Basis>,
    /// Basis for a change that may turn out to be a user choice.
    outside: Option<Basis>,
    pending: Option<Pending>,
    retry: Backoff,
    glow: Glow,
    /// Maximum level of the keyboard `glow` was learned on.
    glow_max: Option<u32>,
    reversals: u32,
    darkened_at: Option<Duration>,
}

impl Engine {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            gates: Gates::default(),
            keyboard: None,
            reading: None,
            automatic: None,
            manual: None,
            outside: None,
            pending: None,
            retry: Backoff::default(),
            glow: Glow::default(),
            glow_max: None,
            reversals: 0,
            darkened_at: None,
        }
    }

    // --- observations ----------------------------------------------------

    pub fn set_gates(&mut self, gates: Gates, now: Duration) {
        if gates != self.gates {
            self.gates = gates;
            self.pending = None;
            self.evaluate(now);
        }
    }

    pub fn gates(&self) -> Gates {
        self.gates
    }

    /// A keyboard was (re)discovered, or is gone.
    pub fn set_keyboard(&mut self, keyboard: Option<(u32, u32)>) {
        if let Some((_, max)) = keyboard
            && self.glow_max.replace(max) != Some(max)
        {
            self.glow = Glow::default();
        }
        self.keyboard = keyboard;
        self.restart();
    }

    /// Forgets readings and the automatic state, so that the next action
    /// needs fresh data and a full stability period. A manual choice stays.
    pub fn restart(&mut self) {
        self.reading = None;
        self.pending = None;
        self.outside = None;
        self.retry.reset();
        self.glow.interrupt();
        self.automatic = match self.manual {
            Some(Basis::Target(target)) => Some(target),
            _ => None,
        };
    }

    /// The user explicitly asked for automation: drop any manual choice, and
    /// whatever was learned, in case the learned glow was the problem.
    pub fn resume_automation(&mut self) {
        self.manual = None;
        self.glow = Glow::default();
        self.reversals = 0;
        self.restart();
    }

    pub fn set_reading(&mut self, lux: f64, now: Duration) {
        if let Some((level, _)) = self.keyboard {
            self.glow.reading(level, lux, now);
        }
        self.reading = Some(Reading { lux, at: now });
        self.evaluate(now);
    }

    pub fn reading_lost(&mut self) {
        self.reading = None;
        self.pending = None;
        self.glow.interrupt();
    }

    /// The level changed without automation doing it and without it being a
    /// user choice (paused, or desktop idle dimming).
    pub fn set_level(&mut self, level: u32, now: Duration) {
        if let Some(keyboard) = &mut self.keyboard {
            self.glow.disturbed(keyboard.0, level, now);
            keyboard.0 = level;
        }
        self.pending = None;
    }

    /// Something changed the level; it is not yet known whether the user did.
    pub fn outside_level(&mut self, level: u32, now: Duration) {
        self.outside.get_or_insert(self.basis());
        self.set_level(level, now);
    }

    /// The user chose `level`.
    pub fn manual_level(&mut self, level: u32, now: Duration) {
        let basis = self.outside.take().unwrap_or(self.basis());
        self.manual = Some(basis);
        if let Basis::Target(target) = basis {
            self.automatic = Some(target);
        }
        self.retry.reset();
        self.reversals = 0;
        self.set_level(level, now);
    }

    /// What automation wants right now, including a target still pending: a
    /// user who acts during the countdown has already seen the new light.
    fn basis(&self) -> Basis {
        match (self.classify(), self.reading, self.automatic) {
            (Some(target), ..) | (None, Some(_), Some(target)) => Basis::Target(target),
            (None, None, _) => Basis::Unknown,
            (None, Some(_), None) => Basis::Hold,
        }
    }

    /// GNOME restored the keyboard after idle dimming. The restored level may
    /// be out of date, so the light has to be judged again.
    pub fn desktop_restored(&mut self, now: Duration) {
        self.outside = None;
        if self.manual.is_none() {
            self.automatic = None;
        }
        self.pending = None;
        self.evaluate(now);
    }

    // --- decisions -------------------------------------------------------

    /// The level to apply now, if a target has been stable for long enough.
    pub fn due(&mut self, now: Duration) -> Option<u32> {
        if self
            .reading
            .is_some_and(|reading| now.saturating_sub(reading.at) > MAX_READING_AGE)
        {
            self.reading_lost();
        }
        self.glow.settle(now);
        self.evaluate(now);
        let pending = self.pending?;
        let (_, max) = self.keyboard?;
        let stable = now >= pending.since + self.stability(pending.target);
        (stable && self.retry.ready(now)).then(|| pending.target.level(max))
    }

    /// `level` was verified on the hardware as the result of [`Self::due`].
    pub fn applied(&mut self, level: u32, now: Duration) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        self.automatic = Some(pending.target);
        self.manual = None;
        self.retry.reset();
        let window = self.config.stability() + REVERSAL;
        if let (Some(keyboard), Some(reading)) = (&mut self.keyboard, self.reading)
            && keyboard.0 != level
        {
            self.glow.changed(keyboard.0, level, reading.lux, now);
            let darker = level < keyboard.0;
            keyboard.0 = level;
            if darker {
                self.darkened_at = Some(now);
            } else if self.darkened_at.is_some_and(|at| now < at + window) {
                self.reversals += 1;
            } else {
                self.reversals = 0;
            }
        }
    }

    /// How long `target` has to be stable. Turning darker takes longer after
    /// repeated reversals, so feedback that was not learned dies down. Turning
    /// brighter is never delayed: in the dark the keys are needed.
    fn stability(&self, target: Target) -> Duration {
        let base = self.config.stability();
        let darker = self
            .keyboard
            .is_some_and(|(level, max)| target.level(max) < level);
        match self.reversals.checked_sub(FREE_REVERSALS + 1) {
            Some(extra) if darker => {
                base + (FIRST_DAMPING.saturating_mul(1 << extra.min(8))).min(MAX_DAMPING)
            }
            _ => base,
        }
    }

    /// The write failed. The target stays pending and is retried later.
    pub fn failed(&mut self, now: Duration) {
        self.retry.fail(now);
    }

    /// When [`Self::due`] could next return something.
    pub fn deadline(&self) -> Option<Duration> {
        let transition = self.glow.transition().map(|(_, until)| until);
        self.pending_until().into_iter().chain(transition).min()
    }

    fn pending_until(&self) -> Option<Duration> {
        let pending = self.pending?;
        let stable = pending.since + self.stability(pending.target);
        Some(self.retry.until().map_or(stable, |until| stable.max(until)))
    }

    fn evaluate(&mut self, now: Duration) {
        if self.gates.closed() || self.keyboard.is_none() || self.reading.is_none() {
            self.pending = None;
            return;
        }
        let Some(target) = self.classify() else {
            self.pending = None;
            return;
        };
        if self.manual == Some(Basis::Unknown) {
            self.manual = Some(Basis::Target(target));
            self.automatic = Some(target);
        }
        let settled = match self.manual {
            Some(basis) => basis == Basis::Target(target),
            None => self.automatic == Some(target),
        };
        if settled {
            self.pending = None;
        } else if self.pending.is_none_or(|pending| pending.target != target) {
            self.pending = Some(Pending { target, since: now });
        }
    }

    /// The target for the current reading; `None` in the hold band, without a
    /// reading, or while it depends on how much of the keyboard's own light
    /// has already arrived at the sensor.
    fn classify(&self) -> Option<Target> {
        let target = self.target_at(self.effective_lux()?);
        if let Some((previous, _)) = self.glow.transition() {
            let earlier = (self.lux()? - self.glow.estimate(previous)).max(0.0);
            if self.target_at(earlier) != target {
                return None;
            }
        }
        target
    }

    fn target_at(&self, lux: f64) -> Option<Target> {
        let t = &self.config.thresholds;
        let maximum = if self.automatic == Some(Target::Maximum) {
            t.maximum_until
        } else {
            t.maximum_below
        };
        if lux < maximum {
            Some(Target::Maximum)
        } else if lux < t.half_below {
            Some(Target::Half)
        } else if lux < t.off_from {
            None
        } else {
            Some(Target::Off)
        }
    }

    // --- inspection ------------------------------------------------------

    pub fn level(&self) -> Option<u32> {
        self.keyboard.map(|keyboard| keyboard.0)
    }

    pub fn lux(&self) -> Option<f64> {
        self.reading.map(|reading| reading.lux)
    }

    /// The reading without the light the keyboard itself contributes.
    pub fn effective_lux(&self) -> Option<f64> {
        let glow = self.level().map_or(0.0, |level| self.glow.estimate(level));
        Some((self.lux()? - glow).max(0.0))
    }

    pub fn is_manual(&self) -> bool {
        self.manual.is_some()
    }

    pub fn automatic(&self) -> Option<Target> {
        self.automatic
    }

    pub fn pending(&self) -> Option<(Target, Duration)> {
        let pending = self.pending?;
        Some((pending.target, self.pending_until()?))
    }
}
