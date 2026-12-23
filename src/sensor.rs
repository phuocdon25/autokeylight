//! Ambient light in lux, from iio-sensor-proxy or directly from IIO sysfs.

use crate::fault::{Fault, FaultKind};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// iio-sensor-proxy, reduced to what is needed.
pub trait LightProxy {
    /// Checks that a lux sensor is present and claims it.
    fn claim(&mut self) -> Result<(), Fault>;
    /// The current level in lux. Fails if the sensor or service is gone.
    fn lux(&mut self) -> Result<f64, Fault>;
    fn release(&mut self);
}

#[derive(Debug, Clone, PartialEq)]
enum Channel {
    /// `*_input`: the kernel already converted to lux.
    Processed(PathBuf),
    /// `*_raw`: lux = (raw + offset) * scale.
    Raw {
        path: PathBuf,
        offset: f64,
        scale: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum Source {
    Proxy,
    Iio { device: String, channel: Channel },
}

pub struct Sensor<P> {
    root: PathBuf,
    configured: Option<String>,
    proxy: P,
    source: Option<Source>,
}

impl<P: LightProxy> Sensor<P> {
    /// `sysfs` is `/sys` outside of tests.
    pub fn new(sysfs: &Path, configured: Option<String>, proxy: P) -> Self {
        Self {
            root: sysfs.join("bus/iio/devices"),
            configured,
            proxy,
            source: None,
        }
    }

    pub fn connect(&mut self) -> Result<(), Fault> {
        self.release();
        let proxy_fault = match self.proxy.claim() {
            Ok(()) => {
                self.source = Some(Source::Proxy);
                return Ok(());
            }
            Err(fault) => fault,
        };
        match find_iio(&self.root, self.configured.as_deref()) {
            Ok((device, channel)) => {
                self.source = Some(Source::Iio { device, channel });
                Ok(())
            }
            Err(iio) => Err(Fault::new(
                iio.kind,
                format!("no usable light sensor: {proxy_fault}; {iio}"),
            )),
        }
    }

    pub fn release(&mut self) {
        if self.source.take() == Some(Source::Proxy) {
            self.proxy.release();
        }
    }

    pub fn connected(&self) -> bool {
        self.source.is_some()
    }

    pub fn read(&mut self) -> Result<f64, Fault> {
        if let Some(Source::Iio { device, channel }) = &mut self.source {
            // Sensors may come and go, and some drivers change the scale.
            let (found, current) = find_iio(&self.root, self.configured.as_deref())?;
            if found != *device {
                return Err(Fault::new(
                    FaultKind::Missing,
                    format!("the light sensor {device} was replaced by {found}"),
                ));
            }
            *channel = current;
        }
        let lux = match &self.source {
            None => return Err(Fault::new(FaultKind::Missing, "no light sensor connected")),
            Some(Source::Proxy) => self.proxy.lux()?,
            Some(Source::Iio { channel, .. }) => match channel {
                Channel::Processed(path) => number(path)?,
                Channel::Raw {
                    path,
                    offset,
                    scale,
                } => (number(path)? + offset) * scale,
            },
        };
        if lux.is_finite() && lux >= 0.0 {
            Ok(lux)
        } else {
            Err(Fault::new(
                FaultKind::Invalid,
                format!("the light sensor reported an invalid value ({lux} lux)"),
            ))
        }
    }

    /// The proxy announces changes, so it only needs a slow liveness check.
    /// Sysfs has no change notification and must be polled.
    pub fn poll_interval(&self) -> Duration {
        match self.source {
            Some(Source::Iio { .. }) => Duration::from_secs(1),
            _ => Duration::from_secs(10),
        }
    }

    pub fn describe(&self) -> Option<String> {
        Some(match self.source.as_ref()? {
            Source::Proxy => "iio-sensor-proxy".into(),
            Source::Iio { device, .. } => format!("IIO sysfs ({device})"),
        })
    }
}

fn number(path: &Path) -> Result<f64, Fault> {
    let text = fs::read_to_string(path).map_err(|error| Fault::io(path, &error))?;
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| {
            Fault::new(
                FaultKind::Invalid,
                format!("{} does not contain a number", path.display()),
            )
        })
}

fn find_iio(root: &Path, configured: Option<&str>) -> Result<(String, Channel), Fault> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Fault::new(FaultKind::Missing, "no IIO light sensor found"));
        }
        Err(error) => return Err(Fault::io(root, &error)),
    };
    let mut usable = Vec::new();
    let mut unusable = None;
    for entry in entries.flatten() {
        let device = entry.file_name().to_string_lossy().into_owned();
        if !device.starts_with("iio:device") || configured.is_some_and(|name| name != device) {
            continue;
        }
        let channels = illuminance_channels(&entry.path());
        let count = channels.len();
        for name in channels {
            match open_channel(&entry.path(), &name) {
                Ok(channel) => usable.push((device.clone(), channel)),
                // With several channels in one device, a broken one must not
                // silently turn an ambiguous device into an unambiguous one.
                Err(fault) if count == 1 => unusable = Some(fault),
                Err(fault) => return Err(fault),
            }
        }
    }
    match (usable.len(), unusable) {
        (1, _) => Ok(usable.remove(0)),
        (0, Some(fault)) => Err(fault),
        (0, None) => Err(match configured {
            Some(name) => Fault::new(
                FaultKind::Missing,
                format!("the configured iio_device \"{name}\" has no illuminance channel"),
            ),
            None => Fault::new(FaultKind::Missing, "no IIO light sensor found"),
        }),
        _ => {
            let mut names: Vec<_> = usable.into_iter().map(|(device, _)| device).collect();
            names.sort();
            names.dedup();
            Err(Fault::new(
                FaultKind::Ambiguous,
                format!(
                    "several light sensor channels found ({}); set iio_device in config.toml",
                    names.join(", ")
                ),
            ))
        }
    }
}

/// Channel prefixes such as `in_illuminance` or `in_illuminance0`. Intensity
/// channels are ignored: they have no defined relation to lux.
fn illuminance_channels(device: &Path) -> BTreeSet<String> {
    fs::read_dir(device)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let channel = name
                .strip_suffix("_raw")
                .or_else(|| name.strip_suffix("_input"))?;
            let index = channel.strip_prefix("in_illuminance")?;
            index
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| channel.to_owned())
        })
        .collect()
}

fn open_channel(device: &Path, name: &str) -> Result<Channel, Fault> {
    let processed = device.join(format!("{name}_input"));
    if processed.exists() {
        return Ok(Channel::Processed(processed));
    }
    let path = device.join(format!("{name}_raw"));
    let scale = attribute(device, name, "scale")?.ok_or_else(|| {
        Fault::new(
            FaultKind::Unsupported,
            format!("{} has no scale, so its unit is unknown", path.display()),
        )
    })?;
    if scale <= 0.0 {
        return Err(Fault::new(
            FaultKind::Invalid,
            format!("{} has an invalid scale ({scale})", path.display()),
        ));
    }
    let offset = attribute(device, name, "offset")?.unwrap_or(0.0);
    Ok(Channel::Raw {
        path,
        offset,
        scale,
    })
}

/// A per-channel attribute, or the one shared by all illuminance channels.
fn attribute(device: &Path, channel: &str, attribute: &str) -> Result<Option<f64>, Fault> {
    for name in [channel, "in_illuminance"] {
        let path = device.join(format!("{name}_{attribute}"));
        if path.exists() {
            return number(&path).map(Some);
        }
    }
    Ok(None)
}
