//! Keyboard backlight discovery, reading and verified writing.
//!
//! The level is always read from sysfs, which is world-readable and is the
//! truth. Writes go through session-authorized D-Bus services:
//!
//! 1. gnome-settings-daemon, when it runs. It caches the level, feeds the
//!    Keyboard control in Quick Settings from that cache, and ignores changes
//!    other programs make through UPower. Going through it is the only way to
//!    keep the menu correct.
//! 2. UPower, then logind, when there is no GNOME, or to correct what the
//!    first step could not express (see [`Keyboard::write`]).

use crate::{
    announcements::{Announcements, Hardware},
    fault::{Fault, FaultKind},
};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

/// The services that can change the backlight or explain a change.
pub trait BacklightBus {
    /// GNOME's cached level in percent; `None` without GNOME or if GNOME
    /// does not manage a keyboard backlight.
    fn desktop_percent(&mut self) -> Result<Option<i32>, Fault>;
    fn desktop_set(&mut self, percent: i32) -> Result<(), Fault>;
    fn upower_set(&mut self, led: &str, level: u32) -> Result<(), Fault>;
    fn logind_set(&mut self, led: &str, level: u32) -> Result<(), Fault>;
    /// Time since the last user input, if the desktop can tell.
    fn idle_time(&mut self) -> Option<Duration>;
    /// Whether level changes made by others are announced.
    fn announces_changes(&mut self) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    /// The hardware was read back at the requested level.
    Verified,
    /// Somebody else chose another level in the meantime.
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Led {
    name: String,
    path: PathBuf,
    /// Tells a device from another one that later got the same name.
    inode: u64,
    max: u32,
    /// GNOME and UPower's legacy object act on "the" keyboard. That is only
    /// certainly this one if there is no other.
    only: bool,
}

pub struct Keyboard<B> {
    root: PathBuf,
    configured: Option<String>,
    pub bus: B,
    led: Option<Led>,
    announcements: Announcements,
    read_back_delay: Duration,
}

/// Same rounding as gnome-settings-daemon's gpm-common.c.
pub fn to_percent(level: u32, max: u32) -> i32 {
    ((level as u64 * 100 + max as u64 / 2) / max as u64) as i32
}

pub fn from_percent(percent: i32, max: u32) -> u32 {
    ((percent.max(0) as u64 * max as u64 + 50) / 100) as u32
}

impl<B: BacklightBus> Keyboard<B> {
    /// `sysfs` is `/sys` outside of tests.
    pub fn new(sysfs: &Path, configured: Option<String>, bus: B) -> Self {
        Self {
            root: sysfs.join("class/leds"),
            configured,
            bus,
            led: None,
            announcements: Announcements::default(),
            read_back_delay: Duration::from_millis(40),
        }
    }

    /// Shortens the wait between read-back attempts (for tests).
    pub fn with_read_back_delay(mut self, delay: Duration) -> Self {
        self.read_back_delay = delay;
        self
    }

    /// Finds the keyboard and returns its current and maximum level.
    pub fn discover(&mut self) -> Result<(u32, u32), Fault> {
        self.led = None;
        self.led = Some(find_led(&self.root, self.configured.as_deref())?);
        let level = self.level()?;
        Ok((level, self.max().unwrap_or_default()))
    }

    /// Looks at all keyboards again. `false` means that the one in use was
    /// replaced; an error, that none can be used any more.
    pub fn still_valid(&mut self) -> Result<bool, Fault> {
        let found = find_led(&self.root, self.configured.as_deref())?;
        let led = self.led()?;
        let same = (&found.name, found.inode, found.max) == (&led.name, led.inode, led.max);
        if same {
            // Another keyboard may have come or gone beside a configured one.
            self.led = Some(found);
        }
        Ok(same)
    }

    pub fn forget(&mut self) {
        self.led = None;
    }

    pub fn name(&self) -> Option<&str> {
        self.led.as_ref().map(|led| led.name.as_str())
    }

    pub fn max(&self) -> Option<u32> {
        self.led.as_ref().map(|led| led.max)
    }

    fn led(&self) -> Result<&Led, Fault> {
        self.led
            .as_ref()
            .ok_or_else(|| Fault::new(FaultKind::Missing, "no keyboard backlight connected"))
    }

    pub fn level(&self) -> Result<u32, Fault> {
        let led = self.led()?;
        let path = led.path.join("brightness");
        let level = integer(&path)?;
        if level > led.max {
            return Err(Fault::new(
                FaultKind::Invalid,
                format!(
                    "{} reports level {level}, above its maximum {}",
                    path.display(),
                    led.max
                ),
            ));
        }
        Ok(level)
    }

    /// GNOME's view of this keyboard, if it is certain to be this one.
    pub fn desktop_percent(&mut self) -> Result<Option<i32>, Fault> {
        if !self.led()?.only {
            return Ok(None);
        }
        self.bus.desktop_percent()
    }

    /// Whether GNOME's menu shows `level`, or there is no menu to be wrong.
    pub fn agrees(&mut self, level: u32) -> bool {
        match (self.desktop_percent(), self.max()) {
            (Ok(None), _) => true,
            (Ok(Some(percent)), Some(max)) => percent == to_percent(level, max),
            _ => false,
        }
    }

    /// Whether a GNOME announcement is a user's doing. `moved` tells if the
    /// hardware is at a level not accounted for yet.
    pub fn announced_by_user(
        &mut self,
        percent: i32,
        source: &str,
        moved: bool,
        now: Duration,
    ) -> Result<bool, Fault> {
        let hardware = Hardware {
            percent: to_percent(self.level()?, self.led()?.max),
            moved,
        };
        Ok(self.announcements.is_user(percent, source, hardware, now))
    }

    /// Changes the level from `previous` to `level` and verifies the result.
    ///
    /// GNOME alone is not always enough. It skips the hardware write if its
    /// cache already holds the requested value (the cache is stale after a
    /// firmware reset or a change by another program), and whole percentages
    /// cannot express every level of a 0-255 keyboard. In exactly those two
    /// cases the level is then set directly, which leaves the menu correct
    /// because GNOME already shows the requested value.
    ///
    /// Also used with `previous` equal to `level`, to correct only the menu.
    /// GNOME offers no way to do that without writing the level once more.
    pub fn write(&mut self, level: u32, previous: u32, now: Duration) -> Result<Written, Fault> {
        let led = self.led()?.clone();
        let level = level.min(led.max);
        if self.desktop_percent()?.is_some() {
            let percent = to_percent(level, led.max);
            let nearest = from_percent(percent, led.max);
            self.announcements.writing(percent, now);
            if let Err(fault) = self.bus.desktop_set(percent) {
                self.announcements.write_failed();
                return Err(fault);
            }
            let actual = self.read_back(nearest)?;
            let shown = self.bus.desktop_percent()?;
            let untouched = shown.is_none_or(|p| p == to_percent(nearest, led.max));
            if actual == level && untouched {
                return Ok(Written::Verified);
            }
            if actual == level && self.level()? == level {
                return Err(Fault::new(
                    FaultKind::Rejected,
                    format!(
                        "{} is at level {level}, but GNOME shows {} %",
                        led.name,
                        shown.unwrap_or_default()
                    ),
                ));
            }
            if !untouched || (actual != nearest && actual != previous) {
                return Ok(Written::Superseded);
            }
        }
        let before = self.level()?;
        if let Err(upower) = self.bus.upower_set(&led.name, level)
            && let Err(logind) = self.bus.logind_set(&led.name, level)
        {
            return Err(Fault::new(
                logind.kind,
                format!("cannot set {}: {upower}; {logind}", led.name),
            ));
        }
        match self.read_back(level)? {
            actual if actual == level => Ok(Written::Verified),
            actual if actual == before => Err(Fault::new(
                FaultKind::Rejected,
                format!("{} accepted level {level} but stayed at {actual}", led.name),
            )),
            _ => Ok(Written::Superseded),
        }
    }

    /// Reads until `expected` shows up; some firmware applies levels late.
    fn read_back(&self, expected: u32) -> Result<u32, Fault> {
        let mut actual = self.level()?;
        for _ in 0..5 {
            if actual == expected {
                break;
            }
            thread::sleep(self.read_back_delay);
            actual = self.level()?;
        }
        Ok(actual)
    }
}

fn integer(path: &Path) -> Result<u32, Fault> {
    let text = fs::read_to_string(path).map_err(|error| Fault::io(path, &error))?;
    text.trim().parse().map_err(|_| {
        Fault::new(
            FaultKind::Invalid,
            format!("{} does not contain a brightness level", path.display()),
        )
    })
}

fn find_led(root: &Path, configured: Option<&str>) -> Result<Led, Fault> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(no_keyboard()),
        Err(error) => return Err(Fault::io(root, &error)),
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.to_ascii_lowercase().contains("kbd_backlight"))
        .collect();
    names.sort();
    let only = names.len() == 1;

    if let Some(wanted) = configured {
        if !names.iter().any(|name| name == wanted) {
            return Err(Fault::new(
                FaultKind::Missing,
                format!("the configured keyboard \"{wanted}\" is not a keyboard backlight here"),
            ));
        }
        return open_led(root, wanted.to_owned(), only);
    }

    let mut usable = Vec::new();
    let mut unusable = None;
    for name in names {
        match open_led(root, name, only) {
            Ok(led) => usable.push(led),
            Err(fault) => unusable = Some(fault),
        }
    }
    match usable.len() {
        1 => Ok(usable.remove(0)),
        0 => Err(unusable.unwrap_or_else(no_keyboard)),
        _ => {
            let names: Vec<_> = usable.iter().map(|led| led.name.as_str()).collect();
            Err(Fault::new(
                FaultKind::Ambiguous,
                format!(
                    "several keyboard backlights found ({}); set keyboard in config.toml",
                    names.join(", ")
                ),
            ))
        }
    }
}

fn no_keyboard() -> Fault {
    Fault::new(
        FaultKind::Missing,
        "no keyboard backlight found (no *kbd_backlight* in /sys/class/leds)",
    )
}

fn open_led(root: &Path, name: String, only: bool) -> Result<Led, Fault> {
    let path = root.join(&name);
    if path.join("multi_intensity").exists() {
        return Err(Fault::new(
            FaultKind::Unsupported,
            format!("{name} is an RGB backlight, which is not supported"),
        ));
    }
    let max = integer(&path.join("max_brightness"))?;
    if max == 0 {
        return Err(Fault::new(
            FaultKind::Unsupported,
            format!("{name} has no adjustable brightness"),
        ));
    }
    let brightness = path.join("brightness");
    fs::metadata(&brightness).map_err(|error| Fault::io(&brightness, &error))?;
    let inode = fs::metadata(&path)
        .map_err(|error| Fault::io(&path, &error))?
        .ino();
    Ok(Led {
        name,
        path,
        inode,
        max,
        only,
    })
}
