//! Optional TOML configuration. Every key has a default; no file is needed.

use serde::Deserialize;
use std::{env, fs, io, path::PathBuf, time::Duration};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub thresholds: Thresholds,
    /// Seconds a target must stay unchanged before it is applied.
    pub stability_seconds: f64,
    /// LED name, needed only when several keyboard backlights exist.
    pub keyboard: Option<String>,
    /// IIO device directory name, needed only when several sensors exist.
    pub iio_device: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Thresholds {
    /// Below this many lux: maximum brightness.
    pub maximum_below: f64,
    /// Once at maximum, stay there until at least this many lux.
    pub maximum_until: f64,
    /// Below this many lux: half brightness.
    pub half_below: f64,
    /// At or above this many lux: off. Between `half_below` and this: hold.
    pub off_from: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            maximum_below: 15.0,
            maximum_until: 20.0,
            half_below: 40.0,
            off_from: 60.0,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            thresholds: Thresholds::default(),
            stability_seconds: 5.0,
            keyboard: None,
            iio_device: None,
        }
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        let base = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(base.join("autokeylight/config.toml"))
    }

    /// Loads the user's file, or the defaults when there is none.
    pub fn load() -> Result<Self, String> {
        let Some(path) = Self::path() else {
            return Ok(Self::default());
        };
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text)
                .map_err(|error| format!("invalid configuration {}: {error}", path.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("cannot read {}: {error}", path.display())),
        }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        let t = &self.thresholds;
        let ordered = [t.maximum_below, t.maximum_until, t.half_below, t.off_from];
        if ordered.iter().any(|value| !value.is_finite()) || t.maximum_below <= 0.0 {
            return Err("thresholds must be positive, finite lux values".into());
        }
        if !ordered.is_sorted() {
            return Err(
                "thresholds must satisfy maximum_below <= maximum_until <= half_below <= off_from"
                    .into(),
            );
        }
        if !(1.0..=300.0).contains(&self.stability_seconds) {
            return Err("stability_seconds must be between 1 and 300".into());
        }
        Ok(())
    }

    pub fn stability(&self) -> Duration {
        Duration::from_secs_f64(self.stability_seconds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_documented_policy() {
        let config = Config::parse("").unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.stability(), Duration::from_secs(5));
        let t = config.thresholds;
        assert_eq!(
            [t.maximum_below, t.maximum_until, t.half_below, t.off_from],
            [15.0, 20.0, 40.0, 60.0]
        );
    }

    #[test]
    fn shipped_example_is_the_default_configuration() {
        let text = include_str!("../data/config.toml");
        assert_eq!(Config::parse(text).unwrap(), Config::default());
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let config =
            Config::parse("keyboard = 'x::kbd_backlight'\n[thresholds]\noff_from = 80").unwrap();
        assert_eq!(config.thresholds.off_from, 80.0);
        assert_eq!(config.thresholds.half_below, 40.0);
        assert_eq!(config.keyboard.as_deref(), Some("x::kbd_backlight"));
    }

    #[test]
    fn bad_files_are_refused() {
        for text in [
            "typo = 1",
            "stability_seconds = 0",
            "stability_seconds = nan",
            "[thresholds]\nmaximum_below = 50",
            "[thresholds]\noff_from = inf",
            "[thresholds]\nmaximum_below = 0",
            "not toml",
        ] {
            assert!(Config::parse(text).is_err(), "accepted: {text}");
        }
    }
}
