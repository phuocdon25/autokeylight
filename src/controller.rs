//! Connects the decision engine to the hardware.
//!
//! Notifications are treated as hints: whatever they claim, the current value
//! is read again before anything is concluded. A late or duplicated message
//! therefore cannot change what the controller believes about the hardware.

use crate::{
    config::Config,
    engine::{Engine, Gates},
    fault::{Backoff, Fault},
    keyboard::{BacklightBus, Keyboard, Written, to_percent},
    sensor::{LightProxy, Sensor},
    session::SessionPort,
    status::{Mode, Status},
};
use std::{path::Path, time::Duration};

/// How long GNOME gets to announce a user's change before a level change is
/// examined for other causes.
const CLASSIFY_AFTER: Duration = Duration::from_secs(1);
const SESSION_CHECK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The light sensor service announced something.
    Light,
    /// The light sensor service appeared or disappeared.
    SensorService,
    /// The keyboard level may have changed.
    Keyboard,
    /// GNOME announced a keyboard brightness.
    Desktop { percent: i32, source: String },
    /// The machine is about to sleep (`true`) or woke up (`false`).
    Sleep(bool),
    /// A login session changed.
    Session,
}

pub struct Controller<P, B, S> {
    engine: Engine,
    sensor: Sensor<P>,
    keyboard: Keyboard<B>,
    session: S,
    gates: Gates,
    unclassified_since: Option<Duration>,
    /// Level before the unclassified change.
    level_before: u32,
    dimmed_since: Duration,
    keyboard_retry: Backoff,
    sensor_retry: Backoff,
    keyboard_poll: Duration,
    sensor_poll: Duration,
    session_poll: Duration,
    keyboard_fault: Option<Fault>,
    sensor_fault: Option<Fault>,
    write_fault: Option<Fault>,
    session_fault: Option<String>,
}

impl<P: LightProxy, B: BacklightBus, S: SessionPort> Controller<P, B, S> {
    pub fn new(config: Config, sysfs: &Path, proxy: P, bus: B, session: S, paused: bool) -> Self {
        let sensor = Sensor::new(sysfs, config.iio_device.clone(), proxy);
        let keyboard = Keyboard::new(sysfs, config.keyboard.clone(), bus);
        Self {
            engine: Engine::new(config),
            sensor,
            keyboard,
            session,
            gates: Gates {
                paused,
                inactive: true,
                ..Gates::default()
            },
            unclassified_since: None,
            level_before: 0,
            dimmed_since: Duration::ZERO,
            keyboard_retry: Backoff::default(),
            sensor_retry: Backoff::default(),
            keyboard_poll: Duration::ZERO,
            sensor_poll: Duration::ZERO,
            session_poll: Duration::ZERO,
            keyboard_fault: None,
            sensor_fault: None,
            write_fault: None,
            session_fault: None,
        }
    }

    /// Shortens hardware read-back waits (for tests).
    pub fn with_read_back_delay(mut self, delay: Duration) -> Self {
        self.keyboard = self.keyboard.with_read_back_delay(delay);
        self
    }

    // --- commands --------------------------------------------------------

    pub fn pause(&mut self, now: Duration) {
        self.gates.paused = true;
        self.settle_classification();
        self.sync_gates(now);
    }

    pub fn resume(&mut self, now: Duration) {
        // Take over the current level first, while it cannot count as a choice.
        self.gates.paused = true;
        self.settle_classification();
        self.observe_keyboard(false, now);
        self.gates.paused = false;
        self.gates.dimmed = false;
        self.sync_gates(now);
        self.engine.resume_automation();
        self.sensor_poll = now;
    }

    // --- events ----------------------------------------------------------

    pub fn handle(&mut self, event: Event, now: Duration) {
        match event {
            Event::Sleep(true) => {
                self.gates.asleep = true;
                self.stand_down(now);
            }
            Event::Sleep(false) => {
                self.gates.asleep = false;
                self.stand_down(now);
                self.session_poll = now;
            }
            Event::Session => self.session_poll = now,
            Event::SensorService => {
                self.sensor.release();
                self.engine.reading_lost();
                self.sensor_retry.reset();
            }
            Event::Light => self.sensor_poll = now,
            Event::Keyboard => self.observe_keyboard(false, now),
            Event::Desktop { percent, source } => {
                let own = self.keyboard.is_own_confirmation(percent, &source);
                self.observe_keyboard(!own, now);
            }
        }
    }

    /// Does everything that is due at `now`.
    pub fn tick(&mut self, now: Duration) {
        if self.gates.asleep {
            return;
        }
        if now >= self.session_poll {
            self.check_session(now);
        }
        if self.gates.inactive {
            return;
        }
        self.poll_keyboard(now);
        self.poll_sensor(now);
        self.classify(now);
        if let Some(level) = self.engine.due(now) {
            self.apply(level, now);
        }
    }

    /// When [`Self::tick`] has to run again if nothing else happens.
    pub fn next_wake(&self, now: Duration) -> Duration {
        if self.gates.asleep {
            return now + SESSION_CHECK;
        }
        let mut wake = self.session_poll;
        if !self.gates.inactive {
            wake = wake.min(match self.engine.level() {
                Some(_) => self.keyboard_poll,
                None => self.keyboard_retry.until().unwrap_or(now),
            });
            wake = wake.min(if self.sensor.connected() {
                self.sensor_poll
            } else {
                self.sensor_retry.until().unwrap_or(now)
            });
            if let Some(since) = self.unclassified_since {
                wake = wake.min(since + CLASSIFY_AFTER);
            }
            if let Some(deadline) = self.engine.deadline() {
                wake = wake.min(deadline);
            }
        }
        wake
    }

    // --- session ---------------------------------------------------------

    fn check_session(&mut self, now: Duration) {
        self.session_poll = now + SESSION_CHECK;
        let refusal = match self.session.session() {
            Ok(session) => session.may_control().err().map(str::to_owned),
            Err(fault) => Some(format!("cannot determine the login session: {fault}")),
        };
        let inactive = refusal.is_some();
        self.session_fault = refusal;
        if inactive != self.gates.inactive {
            note(if inactive {
                "session inactive, leaving the keyboard alone"
            } else {
                "session active"
            });
            self.gates.inactive = inactive;
            self.stand_down(now);
        }
    }

    /// Forgets all devices and readings, so that both are acquired afresh.
    fn stand_down(&mut self, now: Duration) {
        self.sensor.release();
        self.keyboard.forget();
        self.engine.set_keyboard(None);
        self.gates.dimmed = false;
        self.settle_classification();
        self.keyboard_retry.reset();
        self.sensor_retry.reset();
        self.keyboard_fault = None;
        self.sensor_fault = None;
        self.write_fault = None;
        self.sync_gates(now);
    }

    fn sync_gates(&mut self, now: Duration) {
        self.gates.unclassified = self.unclassified_since.is_some();
        self.engine.set_gates(self.gates, now);
    }

    fn settle_classification(&mut self) {
        self.unclassified_since = None;
    }

    // --- keyboard --------------------------------------------------------

    fn poll_keyboard(&mut self, now: Duration) {
        if self.engine.level().is_some() {
            if now >= self.keyboard_poll {
                self.observe_keyboard(false, now);
                self.schedule_keyboard_poll(now);
            }
        } else if self.keyboard_retry.ready(now) {
            match self.keyboard.discover() {
                Ok((level, max)) => {
                    let name = self.keyboard.name().unwrap_or_default();
                    note(&format!("keyboard {name}, level {level} of {max}"));
                    self.keyboard_fault = None;
                    self.write_fault = None;
                    self.keyboard_retry.reset();
                    self.engine.set_keyboard(Some((level, max)));
                    self.sensor_poll = now;
                    self.schedule_keyboard_poll(now);
                }
                Err(fault) => self.keyboard_lost(fault, now),
            }
        }
    }

    fn schedule_keyboard_poll(&mut self, now: Duration) {
        let seconds = if self.keyboard.bus.announces_changes() {
            5
        } else {
            1
        };
        self.keyboard_poll = now + Duration::from_secs(seconds);
    }

    fn keyboard_lost(&mut self, fault: Fault, now: Duration) {
        report(&mut self.keyboard_fault, fault);
        self.keyboard_retry.fail(now);
        self.keyboard.forget();
        self.engine.set_keyboard(None);
        self.settle_classification();
        self.sync_gates(now);
    }

    /// Reads the hardware and works out what a change means. `user` is set
    /// when GNOME just announced a change that is not ours.
    fn observe_keyboard(&mut self, user: bool, now: Duration) {
        let Some(known) = self.engine.level() else {
            return;
        };
        let level = match self.keyboard.level() {
            Ok(level) => level,
            Err(fault) => return self.keyboard_lost(fault, now),
        };
        if self.gates.paused || self.gates.asleep || self.gates.inactive {
            if level != known {
                self.keyboard.outside_change();
                self.engine.set_level(level);
            }
            return;
        }
        let changed = level != known || self.unclassified_since.is_some();
        if !changed {
            return;
        }
        if user || !matches!(self.keyboard.desktop_percent(), Ok(Some(_))) {
            self.settle_classification();
            self.keyboard.outside_change();
            self.gates.dimmed = false;
            note(&format!("level {level} chosen by the user"));
            self.engine.manual_level(level);
            self.sync_gates(now);
        } else if level != known {
            // GNOME announces every change a user makes, but not its own idle
            // dimming. Wait for the announcement before deciding.
            if self.unclassified_since.replace(now).is_none() {
                self.level_before = known;
            }
            self.engine.outside_level(level);
            self.sync_gates(now);
        }
    }

    /// Resolves a change that nobody announced.
    fn classify(&mut self, now: Duration) {
        // Input after the dimming means that the user is back. Usually GNOME
        // has restored the level by then, but not if it was off before.
        let dimmed_for = now.saturating_sub(self.dimmed_since);
        if self.gates.dimmed && (self.keyboard.bus.idle_time()).is_none_or(|idle| idle < dimmed_for)
        {
            self.gates.dimmed = false;
            self.sync_gates(now);
            self.engine.desktop_restored(now);
        }
        if self
            .unclassified_since
            .is_none_or(|since| now < since + CLASSIFY_AFTER)
        {
            return;
        }
        let since = self.unclassified_since.take().unwrap_or(now);
        self.keyboard.outside_change();
        let (Some(level), Some(max)) = (self.engine.level(), self.keyboard.max()) else {
            return self.sync_gates(now);
        };
        // GNOME caches the level of its own changes. A different cached value
        // means that another program changed the hardware.
        let by_desktop = self.keyboard.desktop_percent() == Ok(Some(to_percent(level, max)));
        match self.keyboard.bus.idle_time() {
            Some(_) if by_desktop => {
                self.gates.dimmed = level < self.level_before;
                self.dimmed_since = since;
                self.sync_gates(now);
                self.engine.desktop_restored(now);
            }
            _ => {
                note(&format!("level {level} chosen outside of GNOME"));
                self.gates.dimmed = false;
                self.engine.manual_level(level);
                self.sync_gates(now);
            }
        }
    }

    // --- sensor ----------------------------------------------------------

    fn poll_sensor(&mut self, now: Duration) {
        if !self.sensor.connected() {
            if !self.sensor_retry.ready(now) {
                return;
            }
            if let Err(fault) = self.sensor.connect() {
                return self.sensor_lost(fault, now);
            }
            let source = self.sensor.describe().unwrap_or_default();
            note(&format!("light sensor: {source}"));
        } else if now < self.sensor_poll {
            return;
        }
        match self.sensor.read() {
            Ok(lux) => {
                self.sensor_fault = None;
                self.sensor_retry.reset();
                self.sensor_poll = now + self.sensor.poll_interval();
                self.engine.set_reading(lux, now);
            }
            Err(fault) => self.sensor_lost(fault, now),
        }
    }

    fn sensor_lost(&mut self, fault: Fault, now: Duration) {
        report(&mut self.sensor_fault, fault);
        self.sensor_retry.fail(now);
        self.sensor.release();
        self.engine.reading_lost();
    }

    // --- writing ---------------------------------------------------------

    /// Everything the decision was based on is checked again before writing.
    fn apply(&mut self, level: u32, now: Duration) {
        self.check_session(now);
        self.observe_keyboard(false, now);
        self.sensor_poll = now;
        if self.sensor.connected() {
            self.poll_sensor(now);
        }
        if self.engine.due(now) != Some(level) {
            return;
        }
        let Some(previous) = self.engine.level() else {
            return;
        };
        if previous == level {
            return self.engine.applied(level, now);
        }
        match self.keyboard.write(level, previous) {
            Ok(Written::Verified) => {
                note(&format!("level {previous} -> {level}"));
                self.write_fault = None;
                self.engine.applied(level, now);
            }
            Ok(Written::Superseded) => {
                self.keyboard.outside_change();
                match self.keyboard.level() {
                    Ok(actual) => {
                        note(&format!(
                            "level {actual} chosen by the user during a change"
                        ));
                        self.engine.manual_level(actual);
                    }
                    Err(fault) => self.keyboard_lost(fault, now),
                }
            }
            Err(fault) => {
                report(&mut self.write_fault, fault);
                self.engine.failed(now);
            }
        }
    }

    // --- status ----------------------------------------------------------

    pub fn status(&mut self, now: Duration) -> Status {
        self.observe_keyboard(false, now);
        let pending = self.engine.pending();
        let mut errors: Vec<String> = [&self.keyboard_fault, &self.sensor_fault]
            .into_iter()
            .flatten()
            .map(ToString::to_string)
            .collect();
        errors.extend(self.session_fault.clone());
        let write_blocked = pending.is_some() && self.write_fault.is_some();
        if write_blocked {
            errors.extend(self.write_fault.as_ref().map(ToString::to_string));
        }
        let mode = if self.gates.paused {
            Mode::Paused
        } else if self.gates.asleep {
            Mode::Suspended
        } else if self.gates.inactive {
            Mode::Inactive
        } else if !errors.is_empty() {
            Mode::Blocked
        } else if self.gates.dimmed {
            Mode::DesktopIdle
        } else if self.engine.is_manual() {
            Mode::ManualOverride
        } else {
            Mode::Automatic
        };
        Status {
            version: env!("CARGO_PKG_VERSION").into(),
            mode,
            sensor: self.sensor.describe(),
            lux: self.engine.lux(),
            effective_lux: self.engine.effective_lux(),
            keyboard: self.keyboard.name().map(str::to_owned),
            level: self.engine.level(),
            max_level: self.keyboard.max(),
            automatic_target: self.engine.automatic().map(|t| t.name().into()),
            pending_target: pending.map(|(target, _)| target.name().into()),
            pending_seconds: pending.map(|(_, at)| at.saturating_sub(now).as_secs_f64()),
            desktop_sync: matches!(self.keyboard.desktop_percent(), Ok(Some(_))),
            errors,
        }
    }
}

fn note(message: &str) {
    eprintln!("{message}");
}

/// Stores a fault and logs it, unless it is the one already known.
fn report(slot: &mut Option<Fault>, fault: Fault) {
    if slot.as_ref() != Some(&fault) {
        note(&format!("error: {fault}"));
        *slot = Some(fault);
    }
}
