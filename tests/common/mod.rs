//! A simulated laptop: a sysfs tree in a temporary directory, a room with a
//! light, a keyboard that may shine on the sensor, and stand-ins for the
//! D-Bus services. Time only passes when a test says so.
//!
//! `Gnome` follows gnome-settings-daemon 50.0 (gsd-power-manager.c): it caches
//! the level, skips the hardware write when the cache already matches, ignores
//! changes other programs make through UPower, and dims without announcing it.
#![allow(dead_code)]

use autokeylight::{
    config::Config,
    controller::{Controller, Event},
    fault::{Fault, FaultKind},
    keyboard::{BacklightBus, from_percent, to_percent},
    sensor::LightProxy,
    session::{Session, SessionPort},
    status::{Mode, Status},
};
use std::{cell::RefCell, collections::VecDeque, fs, path::PathBuf, rc::Rc, time::Duration};
use tempfile::TempDir;

pub const LED: &str = "platform::kbd_backlight";
const STEP: Duration = Duration::from_millis(100);

pub struct Gnome {
    pub cache: u32,
    /// What Quick Settings shows: the last announced percentage.
    pub menu: i32,
    /// Level saved while the idle keyboard is dimmed.
    pub undim: Option<u32>,
}

pub struct World {
    pub sysfs: TempDir,
    pub now: Duration,
    pub max: u32,
    pub room: f64,
    /// Lux the keyboard adds to the sensor at a given level.
    pub glow: fn(u32) -> f64,
    /// The same at full brightness, proportional to the level. Added to `glow`.
    pub full_glow: f64,
    /// The hardware level again, to spare the many readings of the light.
    lit: u32,
    /// Delays to use one after another instead of `lag`, one per change.
    pub lags: Vec<Duration>,
    /// Added to the readings, a new one each second.
    pub noise: Vec<f64>,
    /// Time constant of a sensor that approaches the new value slowly.
    pub smoothing: f64,
    smoothed: Option<f64>,
    /// Time the sensor takes to show a change of the keyboard level.
    pub lag: Duration,
    /// The level whose light the sensor sees, and those still on their way.
    seen: u32,
    arriving: VecDeque<(Duration, u32)>,
    pub proxy: Option<Fault>,
    pub proxy_override: Option<f64>,
    pub claims: u32,
    pub gnome: Option<Gnome>,
    pub session: Session,
    pub idle: Duration,
    /// Refuse writes with this fault.
    pub deny: Option<Fault>,
    /// Accept writes without effect.
    pub ignore_writes: bool,
    /// Run right after the next write reached the hardware.
    pub interfere: Option<fn(&mut World)>,
    /// Hold GNOME notifications back until released.
    pub hold_notifications: bool,
    pub held: Vec<Event>,
    pub events: VecDeque<Event>,
    /// Every level AutoKeyLight wrote to the hardware, with its time.
    pub writes: Vec<(Duration, u32)>,
    pub attempts: Vec<Duration>,
}

impl World {
    pub fn led(&self) -> PathBuf {
        self.sysfs.path().join("class/leds").join(LED)
    }

    pub fn hardware(&self) -> u32 {
        let text = fs::read_to_string(self.led().join("brightness")).unwrap();
        text.trim().parse().unwrap()
    }

    pub fn set_hardware(&mut self, level: u32) {
        if level != self.lit && !self.lags.is_empty() {
            self.lag = self.lags.remove(0);
            self.lags.push(self.lag);
        }
        self.lit = level;
        if self.lag.is_zero() && self.arriving.is_empty() {
            self.seen = level;
        } else {
            // Light never overtakes earlier light.
            let last = self.arriving.back().map_or(Duration::ZERO, |last| last.0);
            let at = last.max(self.now + self.lag);
            self.arriving.push_back((at, level));
        }
        fs::write(self.led().join("brightness"), format!("{level}\n")).unwrap();
    }

    /// What the sensor is exposed to, as far as it has arrived.
    fn light(&self) -> f64 {
        let share = self.seen as f64 / self.max as f64;
        self.room + (self.glow)(self.seen) + self.full_glow * share
    }

    fn sensor_lux(&self) -> f64 {
        self.proxy_override.unwrap_or_else(|| {
            let light = self.smoothed.unwrap_or_else(|| self.light());
            (light + self.noise[0]).max(0.0)
        })
    }

    fn emit(&mut self, event: Event) {
        if self.hold_notifications {
            self.held.push(event);
        } else {
            self.events.push_back(event);
        }
    }

    /// UPower writes and announces; `ours` marks AutoKeyLight's own writes.
    fn upower(&mut self, level: u32, ours: bool) -> Result<(), Fault> {
        if ours {
            self.attempts.push(self.now);
            if let Some(fault) = &self.deny {
                return Err(fault.clone());
            }
        }
        if !(ours && self.ignore_writes) {
            self.set_hardware(level);
        }
        if ours {
            self.writes.push((self.now, level));
        }
        self.emit(Event::Written(level));
        if ours && let Some(interfere) = self.interfere.take() {
            interfere(self);
        }
        Ok(())
    }

    fn gnome_set(&mut self, percent: i32, ours: bool) -> Result<(), Fault> {
        let level = from_percent(percent, self.max);
        if self.gnome.as_ref().unwrap().cache != level {
            self.upower(level, ours)?;
            // Interference may have changed the cache already; then the user's
            // request was handled after this one.
            if self.interfered(ours, level) {
                return Ok(());
            }
            self.gnome.as_mut().unwrap().cache = level;
        }
        self.announce(level);
        Ok(())
    }

    fn interfered(&self, ours: bool, level: u32) -> bool {
        ours && !self.ignore_writes && self.hardware() != level
    }

    fn announce(&mut self, level: u32) {
        let percent = to_percent(level, self.max);
        self.gnome.as_mut().unwrap().menu = percent;
        self.emit(Event::Desktop {
            percent,
            source: "set property".into(),
        });
    }

    /// Another program sets the level through UPower. GNOME ignores that.
    pub fn upower_only(&mut self, level: u32) {
        self.upower(level, false).unwrap();
    }

    /// The user picks a level in Quick Settings.
    pub fn quick_settings(&mut self, percent: i32) {
        self.idle = Duration::ZERO;
        self.gnome_set(percent, false).unwrap();
    }

    /// A brightness key handled by the firmware, announced as "internal".
    pub fn firmware_key(&mut self, level: u32) {
        self.idle = Duration::ZERO;
        self.set_hardware(level);
        self.emit(Event::Written(level));
        let percent = to_percent(level, self.max);
        if let Some(gnome) = &mut self.gnome {
            gnome.cache = level;
            gnome.menu = percent;
            self.emit(Event::Desktop {
                percent,
                source: "internal".into(),
            });
        }
    }

    /// The user locks or unlocks. Neither the screen nor the keyboard
    /// necessarily go dark.
    pub fn lock(&mut self, locked: bool) {
        self.session.locked = locked;
        self.emit(Event::Session);
    }

    /// The screen goes blank, or comes back. Not necessarily locked.
    pub fn blank(&mut self, blank: bool) {
        self.session.blank = blank;
        self.emit(Event::Session);
    }

    /// A second keyboard backlight is plugged in.
    pub fn plug(&mut self, name: &str) {
        let path = self.led().with_file_name(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("max_brightness"), "2\n").unwrap();
        fs::write(path.join("brightness"), "0\n").unwrap();
    }

    /// The keyboard is registered anew, as after a reconnection. `device` is
    /// what sysfs says about the hardware: attributes of its directory.
    pub fn reregister(&mut self, device: Option<&[(&str, &str)]>) {
        let led = self.led();
        let level = self.hardware();
        let old = led.with_file_name(format!("old{}", self.now.as_nanos()));
        fs::rename(&led, old).unwrap();
        self.plug(LED);
        fs::write(led.join("brightness"), format!("{level}\n")).unwrap();
        self.describe(device);
        self.emit(Event::Topology);
    }

    pub fn describe(&mut self, device: Option<&[(&str, &str)]>) {
        let Some(attributes) = device else { return };
        let path = self.sysfs.path().join("devices/keyboard");
        fs::create_dir_all(&path).unwrap();
        for (name, value) in attributes {
            fs::write(path.join(name), value).unwrap();
        }
        std::os::unix::fs::symlink(path, self.led().join("device")).unwrap();
    }

    pub fn unplug(&mut self, name: &str) {
        fs::remove_dir_all(self.led().with_file_name(name)).unwrap();
    }

    /// The screen goes blank because of idleness or a lock, or comes back
    /// after user input. GNOME blanks only while its screen shield is active.
    pub fn gnome_idle(&mut self, idle: bool) {
        self.blank(idle);
        self.gnome_dim(idle);
    }

    /// GNOME turns the keyboard off, or back on after user input. Not
    /// announced. On its own this is the dimming shortly before blanking.
    pub fn gnome_dim(&mut self, idle: bool) {
        if !idle {
            self.idle = Duration::ZERO;
        }
        let gnome = self.gnome.as_mut().unwrap();
        let level = if idle {
            gnome.undim = Some(gnome.cache);
            0
        } else {
            gnome.undim.take().unwrap()
        };
        let changed = gnome.cache != level;
        gnome.cache = level;
        if changed {
            self.upower(level, false).unwrap();
        }
    }
}

type Shared = Rc<RefCell<World>>;

pub struct Fake(Shared);

impl LightProxy for Fake {
    fn claim(&mut self) -> Result<(), Fault> {
        self.lux()?;
        self.0.borrow_mut().claims += 1;
        Ok(())
    }
    fn lux(&mut self) -> Result<f64, Fault> {
        let world = self.0.borrow();
        match &world.proxy {
            Some(fault) => Err(fault.clone()),
            None => Ok(world.sensor_lux()),
        }
    }
    fn release(&mut self) {
        self.0.borrow_mut().claims -= 1;
    }
}

impl BacklightBus for Fake {
    fn desktop_percent(&mut self) -> Result<Option<i32>, Fault> {
        let world = self.0.borrow();
        Ok(world.gnome.as_ref().map(|g| to_percent(g.cache, world.max)))
    }
    fn desktop_set(&mut self, percent: i32) -> Result<(), Fault> {
        self.0.borrow_mut().gnome_set(percent, true)
    }
    fn upower_set(&mut self, _: &str, level: u32) -> Result<(), Fault> {
        self.0.borrow_mut().upower(level, true)
    }
    fn logind_set(&mut self, _: &str, _: u32) -> Result<(), Fault> {
        Err(fault(FaultKind::Permission, "logind: Access denied"))
    }
    fn idle_time(&mut self) -> Option<Duration> {
        let world = self.0.borrow();
        world.gnome.as_ref().map(|_| world.idle)
    }
    fn announces_changes(&mut self) -> bool {
        true
    }
}

impl SessionPort for Fake {
    fn session(&mut self) -> Result<Session, Fault> {
        Ok(self.0.borrow().session.clone())
    }
}

pub fn fault(kind: FaultKind, message: &str) -> Fault {
    Fault::new(kind, message)
}

pub struct Laptop {
    pub world: Shared,
    pub controller: Controller<Fake, Fake, Fake>,
    wake: Duration,
    announced: Option<f64>,
}

impl Laptop {
    /// A GNOME laptop with the reference 0-2 keyboard, currently off.
    pub fn new(room: f64) -> Self {
        Self::with(room, 2, 0, Config::default())
    }

    pub fn with(room: f64, max: u32, level: u32, config: Config) -> Self {
        let sysfs = TempDir::new().unwrap();
        let led = sysfs.path().join("class/leds").join(LED);
        fs::create_dir_all(&led).unwrap();
        fs::write(led.join("max_brightness"), format!("{max}\n")).unwrap();
        fs::write(led.join("brightness"), format!("{level}\n")).unwrap();
        let path = sysfs.path().to_owned();
        let world = Rc::new(RefCell::new(World {
            sysfs,
            now: Duration::from_secs(1000),
            max,
            room,
            glow: |_| 0.0,
            full_glow: 0.0,
            lit: level,
            lags: Vec::new(),
            noise: vec![0.0],
            smoothing: 0.0,
            smoothed: None,
            lag: Duration::ZERO,
            seen: level,
            arriving: VecDeque::new(),
            proxy: None,
            proxy_override: None,
            claims: 0,
            gnome: Some(Gnome {
                cache: level,
                menu: to_percent(level, max),
                undim: None,
            }),
            session: Session {
                active: true,
                remote: false,
                seat: "seat0".into(),
                class: "user".into(),
                locked: false,
                blank: false,
            },
            idle: Duration::ZERO,
            deny: None,
            ignore_writes: false,
            interfere: None,
            hold_notifications: false,
            held: Vec::new(),
            events: VecDeque::new(),
            writes: Vec::new(),
            attempts: Vec::new(),
        }));
        let fake = || Fake(world.clone());
        let controller = Controller::new(config, &path, fake(), fake(), fake(), false)
            .with_read_back_delay(Duration::ZERO);
        Self {
            controller,
            world,
            wake: Duration::ZERO,
            announced: None,
        }
    }

    pub fn without_gnome(self) -> Self {
        self.world.borrow_mut().gnome = None;
        self
    }

    /// Lets time pass, running the controller only when the real event loop
    /// would: on a notification, or at the wake-up time it asked for.
    pub fn run(&mut self, seconds: f64) {
        let end = self.world.borrow().now + Duration::from_secs_f64(seconds);
        self.pump();
        while self.world.borrow().now < end {
            {
                let mut world = self.world.borrow_mut();
                world.now += STEP;
                world.idle += STEP;
                if world.now.subsec_millis() < 100 {
                    world.noise.rotate_left(1);
                }
                while let Some((at, level)) = world.arriving.front().copied()
                    && at <= world.now
                {
                    world.seen = level;
                    world.arriving.pop_front();
                }
                if world.smoothing > 0.0 {
                    let old = world.smoothed.take();
                    let new = world.light();
                    let share = 1.0 - (-STEP.as_secs_f64() / world.smoothing).exp();
                    let old = old.unwrap_or(new);
                    world.smoothed = Some(old + (new - old) * share);
                }
            }
            self.pump();
        }
    }

    fn pump(&mut self) {
        let now = self.world.borrow().now;
        let lux = self.world.borrow().sensor_lux();
        let mut active = now >= self.wake;
        if self.world.borrow().proxy.is_none() && self.announced.replace(lux) != Some(lux) {
            self.world.borrow_mut().events.push_back(Event::Light);
        }
        loop {
            let event = self.world.borrow_mut().events.pop_front();
            let Some(event) = event else { break };
            self.controller.handle(event, now);
            active = true;
        }
        if active {
            self.controller.tick(now);
            self.wake = self.controller.next_wake(now);
            assert!(self.wake > now, "busy loop at {now:?}");
        }
    }

    pub fn hold(&mut self, lux: f64, seconds: f64) {
        self.world.borrow_mut().room = lux;
        self.run(seconds);
    }

    pub fn event(&mut self, event: Event) {
        self.world.borrow_mut().events.push_back(event);
        self.pump();
    }

    pub fn pause(&mut self) {
        let now = self.world.borrow().now;
        self.controller.pause(now);
        self.wake = now;
    }

    pub fn resume(&mut self) {
        let now = self.world.borrow().now;
        self.controller.resume(now);
        self.wake = now;
    }

    pub fn user(&mut self, action: impl FnOnce(&mut World)) {
        action(&mut self.world.borrow_mut());
    }

    pub fn status(&mut self) -> Status {
        let now = self.world.borrow().now;
        self.controller.status(now)
    }

    pub fn mode(&mut self) -> Mode {
        self.status().mode
    }

    pub fn level(&self) -> u32 {
        self.world.borrow().hardware()
    }

    pub fn writes(&self) -> Vec<u32> {
        self.world.borrow().writes.iter().map(|w| w.1).collect()
    }

    /// Hardware, status and the Quick Settings menu all show `level`.
    #[track_caller]
    pub fn assert_everywhere(&mut self, level: u32) {
        let status = self.status();
        let world = self.world.borrow();
        assert_eq!(world.hardware(), level, "hardware");
        assert_eq!(status.level, Some(level), "status");
        let gnome = world.gnome.as_ref().unwrap();
        assert_eq!(gnome.menu, to_percent(level, world.max), "menu");
    }
}
