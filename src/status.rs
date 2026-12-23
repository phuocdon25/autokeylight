//! The status report shared by the daemon and the command line client.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Automatic,
    ManualOverride,
    Paused,
    /// Another session is in the foreground, or this is not a local desktop.
    Inactive,
    Suspended,
    /// The screen is locked or blank.
    Locked,
    /// GNOME dimmed the keyboard because nobody is using the computer.
    DesktopIdle,
    /// Automation cannot work; see `errors`.
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    pub mode: Mode,
    pub sensor: Option<String>,
    /// The valid reading, if there is one.
    pub lux: Option<f64>,
    /// `lux` without the keyboard's own light.
    pub effective_lux: Option<f64>,
    pub keyboard: Option<String>,
    /// Read from the hardware when the status was requested.
    pub level: Option<u32>,
    pub max_level: Option<u32>,
    /// Last automatic target reached: off, half or maximum.
    pub automatic_target: Option<String>,
    pub pending_target: Option<String>,
    pub pending_seconds: Option<f64>,
    /// Whether GNOME Quick Settings shows this level.
    pub desktop_sync: bool,
    /// What it shows; `None` if GNOME does not control this keyboard.
    pub desktop_percent: Option<i32>,
    pub errors: Vec<String>,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mode = match self.mode {
            Mode::Automatic => "automatic",
            Mode::ManualOverride => "manual override (until the light changes, or `resume`)",
            Mode::Paused => "paused (use `autokeylight resume`)",
            Mode::Inactive => "inactive (this session is not in control)",
            Mode::Suspended => "suspended",
            Mode::Locked => "waiting (the screen is locked or blank)",
            Mode::DesktopIdle => "waiting (GNOME dimmed the idle keyboard)",
            Mode::Blocked => "blocked (see error)",
        };
        writeln!(f, "Mode:      {mode}")?;
        writeln!(f, "Sensor:    {}", self.sensor.as_deref().unwrap_or("none"))?;
        match (self.lux, self.effective_lux) {
            (Some(lux), Some(room)) if (lux - room).abs() >= 0.05 => writeln!(
                f,
                "Light:     {lux:.1} lux ({room:.1} without the keyboard's own light)"
            )?,
            (Some(lux), _) => writeln!(f, "Light:     {lux:.1} lux")?,
            (None, _) => writeln!(f, "Light:     no valid reading")?,
        }
        writeln!(
            f,
            "Keyboard:  {}",
            self.keyboard.as_deref().unwrap_or("none")
        )?;
        match (self.level, self.max_level) {
            (Some(level), Some(max)) => writeln!(f, "Level:     {level} of {max}")?,
            _ => writeln!(f, "Level:     unknown")?,
        }
        if let Some(target) = &self.automatic_target {
            writeln!(f, "Target:    {target}")?;
        }
        if let (Some(target), Some(seconds)) = (&self.pending_target, self.pending_seconds) {
            writeln!(f, "Pending:   {target} in {seconds:.0} s")?;
        }
        match (self.desktop_sync, self.desktop_percent) {
            (true, _) => writeln!(f, "GNOME sync: yes")?,
            (false, Some(shown)) => writeln!(
                f,
                "GNOME sync: no (it shows {shown} % until the next automatic change)"
            )?,
            (false, None) => writeln!(f, "GNOME sync: not available")?,
        }
        for error in &self.errors {
            writeln!(f, "Error:     {error}")?;
        }
        Ok(())
    }
}
