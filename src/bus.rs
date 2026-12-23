//! The real D-Bus services behind the hardware traits.
//!
//! Each bus has one connection, owned by a listener thread that turns signals
//! into [`Event`]s. The main thread makes its calls over the same connection.
//! For the system bus this is required: iio-sensor-proxy sends light changes
//! only to the connection that claimed the sensor.

use crate::{
    controller::Event,
    fault::{Fault, FaultKind},
    keyboard::BacklightBus,
    sensor::LightProxy,
    session::{Session, SessionPort},
};
use std::{collections::HashMap, future::poll_fn, pin::Pin, sync::mpsc, thread, time::Duration};
use zbus::{
    Connection, DynamicType, Message, MessageStream, OwnedObjectPath, OwnedVariant, Variant,
    block_on, connection::Builder, export::futures_core::Stream, fdo,
};

const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Owned by GNOME Shell itself; `org.gnome.ScreenSaver` only relays to it.
const SHIELD: &str = "org.gnome.Shell.ScreenShield";
const SHIELD_PATH: &str = "/org/gnome/ScreenSaver";
const SHIELD_INTERFACE: &str = "org.gnome.ScreenSaver";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

const SENSOR: &str = "net.hadess.SensorProxy";
const SENSOR_PATH: &str = "/net/hadess/SensorProxy";
const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_KBD: &str = "org.freedesktop.UPower.KbdBacklight";
const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_SESSION: &str = "org.freedesktop.login1.Session";
/// logind resolves this to the caller's graphical session, also for services
/// of the user manager, which are not part of any session themselves.
const LOGIND_AUTO: &str = "/org/freedesktop/login1/session/auto";
const GNOME: &str = "org.gnome.SettingsDaemon.Power";
const GNOME_PATH: &str = "/org/gnome/SettingsDaemon/Power";
const GNOME_KBD: &str = "org.gnome.SettingsDaemon.Power.Keyboard";
const IDLE: &str = "org.gnome.Mutter.IdleMonitor";
const IDLE_PATH: &str = "/org/gnome/Mutter/IdleMonitor/Core";

const SYSTEM_RULES: &[&str] = &[
    "type='signal',sender='net.hadess.SensorProxy',path='/net/hadess/SensorProxy',\
     interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
    "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',\
     arg0='net.hadess.SensorProxy'",
    "type='signal',sender='org.freedesktop.UPower',\
     path_namespace='/org/freedesktop/UPower/KbdBacklight'",
    "type='signal',sender='org.freedesktop.UPower',path='/org/freedesktop/UPower',\
     interface='org.freedesktop.UPower'",
    "type='signal',sender='org.freedesktop.login1',\
     interface='org.freedesktop.login1.Manager',member='PrepareForSleep'",
    "type='signal',sender='org.freedesktop.login1',\
     path_namespace='/org/freedesktop/login1/session',\
     interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
];
const SESSION_RULES: &[&str] = &[
    "type='signal',sender='org.gnome.SettingsDaemon.Power',\
     interface='org.gnome.SettingsDaemon.Power.Keyboard',member='BrightnessChanged'",
    "type='signal',sender='org.gnome.Shell.ScreenShield',path='/org/gnome/ScreenSaver',\
     interface='org.gnome.ScreenSaver',member='ActiveChanged'",
];

/// A message for the main loop.
pub enum Notice<C> {
    Hardware(Event),
    Command(C),
    /// A bus connection is gone; nothing works without it.
    BusLost(&'static str),
}

/// Connects to both buses and starts their listener threads.
pub fn connect<C: Send + 'static>(
    notices: &mpsc::Sender<Notice<C>>,
) -> Result<(Connection, Connection), String> {
    Ok((
        listen("system", Builder::system(), SYSTEM_RULES, notices.clone())?,
        listen(
            "session",
            Builder::session(),
            SESSION_RULES,
            notices.clone(),
        )?,
    ))
}

fn listen<C: Send + 'static>(
    name: &'static str,
    builder: Builder<'static>,
    rules: &'static [&'static str],
    notices: mpsc::Sender<Notice<C>>,
) -> Result<Connection, String> {
    let (ready, connected) = mpsc::channel();
    let run = move || {
        block_on(async {
            let setup = async {
                let connection = builder.method_timeout(CALL_TIMEOUT).build().await?;
                let stream = MessageStream::from(&connection);
                for rule in rules {
                    connection
                        .call_method(
                            Some("org.freedesktop.DBus"),
                            "/org/freedesktop/DBus",
                            Some("org.freedesktop.DBus"),
                            "AddMatch",
                            rule,
                        )
                        .await?;
                }
                Ok::<_, zbus::Error>((connection, stream))
            };
            let mut stream = match setup.await {
                Ok((connection, stream)) => {
                    let _ = ready.send(Ok(connection));
                    stream
                }
                Err(error) => {
                    let _ = ready.send(Err(format!("cannot use the {name} bus: {error}")));
                    return;
                }
            };
            while let Some(message) = poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await {
                let Ok(message) = message else { break };
                if let Some(event) = translate(&message)
                    && notices.send(Notice::Hardware(event)).is_err()
                {
                    return;
                }
            }
            let _ = notices.send(Notice::BusLost(name));
        });
    };
    thread::Builder::new()
        .name(format!("{name}-bus"))
        .spawn(run)
        .map_err(|error| format!("cannot start a thread: {error}"))?;
    connected
        .recv()
        .map_err(|_| format!("the {name} bus listener stopped"))?
}

fn translate(message: &Message) -> Option<Event> {
    if message.message_type() != zbus::message::Type::Signal {
        return None;
    }
    let header = message.header();
    let path = header.path()?.as_str();
    match (header.interface()?.as_str(), header.member()?.as_str()) {
        (PROPERTIES, "PropertiesChanged") if path == SENSOR_PATH => Some(Event::Light),
        (PROPERTIES, "PropertiesChanged") => Some(Event::Session),
        ("org.freedesktop.DBus", "NameOwnerChanged") => Some(Event::SensorService),
        // Every change is announced twice; the older signal is redundant.
        (UPOWER_KBD, "BrightnessChangedWithSource") => {
            let level = message.body().deserialize::<(i32, String)>();
            Some(level.map_or(Event::Keyboard, |(level, _)| {
                u32::try_from(level).map_or(Event::Keyboard, Event::Written)
            }))
        }
        (UPOWER, "DeviceAdded" | "DeviceRemoved") => Some(Event::Topology),
        (SHIELD_INTERFACE, "ActiveChanged") => Some(Event::Session),
        ("org.freedesktop.login1.Manager", "PrepareForSleep") => {
            Some(Event::Sleep(message.body().deserialize().ok()?))
        }
        (GNOME_KBD, "BrightnessChanged") => {
            let (percent, source) = message.body().deserialize().ok()?;
            Some(Event::Desktop { percent, source })
        }
        _ => None,
    }
}

fn fault(service: &str, error: &zbus::Error) -> Fault {
    let text = error.to_string();
    let denied = matches!(error, zbus::Error::FDO(inner)
        if matches!(**inner, fdo::Error::AccessDenied(_) | fdo::Error::AuthFailed(_)))
        || text.contains("NotAuthorized")
        || text.contains("Not Authorized");
    let kind = if denied {
        FaultKind::Permission
    } else {
        FaultKind::Unavailable
    };
    Fault::new(kind, format!("{service}: {text}"))
}

fn call<B>(
    bus: &Connection,
    service: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<Message>
where
    B: serde::Serialize + DynamicType,
{
    block_on(bus.call_method(Some(service), path, Some(interface), method, body))
}

fn properties(
    bus: &Connection,
    service: &str,
    path: &str,
    interface: &str,
) -> Result<HashMap<String, OwnedVariant>, Fault> {
    call(bus, service, path, PROPERTIES, "GetAll", &interface)
        .and_then(|reply| reply.body().deserialize())
        .map_err(|error| fault(service, &error))
}

fn take<T: TryFrom<OwnedVariant>>(
    properties: &mut HashMap<String, OwnedVariant>,
    service: &str,
    name: &str,
) -> Result<T, Fault> {
    properties
        .remove(name)
        .and_then(|value| T::try_from(value).ok())
        .ok_or_else(|| {
            Fault::new(
                FaultKind::Unavailable,
                format!("{service} does not provide {name}"),
            )
        })
}

/// Does not start the service, unlike an ordinary call to it.
fn running(bus: &Connection, service: &str) -> bool {
    call(
        bus,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        &service,
    )
    .and_then(|reply| reply.body().deserialize())
    .unwrap_or(false)
}

pub struct ProxyClient(pub Connection);

impl LightProxy for ProxyClient {
    fn claim(&mut self) -> Result<(), Fault> {
        self.lux_property()?;
        // If nobody else uses the sensor, this returns after its first
        // measurement, so the level read afterwards is fresh.
        call(&self.0, SENSOR, SENSOR_PATH, SENSOR, "ClaimLight", &())
            .map(drop)
            .map_err(|error| fault(SENSOR, &error))
    }

    fn lux(&mut self) -> Result<f64, Fault> {
        self.lux_property()
    }

    fn release(&mut self) {
        let _ = call(&self.0, SENSOR, SENSOR_PATH, SENSOR, "ReleaseLight", &());
    }
}

impl ProxyClient {
    fn lux_property(&self) -> Result<f64, Fault> {
        let mut all = properties(&self.0, SENSOR, SENSOR_PATH, SENSOR)?;
        if !take::<bool>(&mut all, SENSOR, "HasAmbientLight")? {
            return Err(Fault::new(
                FaultKind::Missing,
                "iio-sensor-proxy has no ambient light sensor",
            ));
        }
        let unit: String = take(&mut all, SENSOR, "LightLevelUnit")?;
        if unit != "lux" {
            return Err(Fault::new(
                FaultKind::Unsupported,
                format!("iio-sensor-proxy reports light in \"{unit}\" units instead of lux"),
            ));
        }
        take(&mut all, SENSOR, "LightLevel")
    }
}

pub struct LogindClient {
    pub system: Connection,
    pub session: Connection,
}

impl LogindClient {
    /// GNOME sets logind's locked hint when it locks, and activates its screen
    /// shield when the screen goes blank. Blanking without a lock only does
    /// the latter; waking up at the lock screen only reverts the latter; and
    /// while locking, the hint comes first. So either one counts.
    fn screen_blank(&self) -> Result<bool, Fault> {
        if !running(&self.session, SHIELD) {
            return Ok(false);
        }
        call(
            &self.session,
            SHIELD,
            SHIELD_PATH,
            SHIELD_INTERFACE,
            "GetActive",
            &(),
        )
        .and_then(|reply| reply.body().deserialize())
        .map_err(|error| fault(SHIELD, &error))
    }
}

impl SessionPort for LogindClient {
    fn session(&mut self) -> Result<Session, Fault> {
        let mut all = properties(&self.system, LOGIND, LOGIND_AUTO, LOGIND_SESSION)?;
        let (seat, _): (String, OwnedObjectPath) = take(&mut all, LOGIND, "Seat")?;
        Ok(Session {
            active: take(&mut all, LOGIND, "Active")?,
            remote: take(&mut all, LOGIND, "Remote")?,
            class: take(&mut all, LOGIND, "Class")?,
            locked: take(&mut all, LOGIND, "LockedHint")?,
            blank: self.screen_blank()?,
            seat,
        })
    }
}

pub struct BacklightClient {
    pub system: Connection,
    pub session: Connection,
}

impl BacklightClient {
    /// The UPower object for `led`. Older versions only have one object that
    /// does not say which LED it controls, so it is not used.
    fn upower_object(&self, led: &str) -> Result<String, Fault> {
        let reply = call(
            &self.system,
            UPOWER,
            "/org/freedesktop/UPower",
            UPOWER,
            "EnumerateKbdBacklights",
            &(),
        )
        .map_err(|error| fault(UPOWER, &error))?;
        let paths: Vec<OwnedObjectPath> = reply
            .body()
            .deserialize()
            .map_err(|error| fault(UPOWER, &error))?;
        for path in paths {
            let mut all = properties(&self.system, UPOWER, path.as_str(), UPOWER_KBD)?;
            let native: String = take(&mut all, UPOWER, "NativePath")?;
            if native.rsplit('/').next() == Some(led) {
                return Ok(path.as_str().to_owned());
            }
        }
        Err(Fault::new(
            FaultKind::Missing,
            format!("UPower does not manage {led}"),
        ))
    }
}

impl BacklightBus for BacklightClient {
    fn desktop_percent(&mut self) -> Result<Option<i32>, Fault> {
        if !running(&self.session, GNOME) {
            return Ok(None);
        }
        let body = (GNOME_KBD, "Brightness");
        match call(&self.session, GNOME, GNOME_PATH, PROPERTIES, "Get", &body) {
            Ok(reply) => {
                let percent = reply
                    .body()
                    .deserialize::<OwnedVariant>()
                    .and_then(i32::try_from)
                    .map_err(|error| fault(GNOME, &error))?;
                Ok((percent >= 0).then_some(percent))
            }
            // GNOME runs but does not manage a keyboard backlight.
            Err(zbus::Error::FDO(error)) if matches!(*error, fdo::Error::Failed(_)) => Ok(None),
            Err(error) => Err(fault(GNOME, &error)),
        }
    }

    fn desktop_set(&mut self, percent: i32) -> Result<(), Fault> {
        let body = (GNOME_KBD, "Brightness", Variant::from(percent));
        call(&self.session, GNOME, GNOME_PATH, PROPERTIES, "Set", &body)
            .map(drop)
            .map_err(|error| fault(GNOME, &error))
    }

    fn upower_set(&mut self, led: &str, level: u32) -> Result<(), Fault> {
        let path = self.upower_object(led)?;
        let level = level as i32;
        call(
            &self.system,
            UPOWER,
            &path,
            UPOWER_KBD,
            "SetBrightness",
            &level,
        )
        .map(drop)
        .map_err(|error| fault(UPOWER, &error))
    }

    fn logind_set(&mut self, led: &str, level: u32) -> Result<(), Fault> {
        let body = ("leds", led, level);
        call(
            &self.system,
            LOGIND,
            LOGIND_AUTO,
            LOGIND_SESSION,
            "SetBrightness",
            &body,
        )
        .map(drop)
        .map_err(|error| fault(LOGIND, &error))
    }

    fn idle_time(&mut self) -> Option<Duration> {
        if !running(&self.session, IDLE) {
            return None;
        }
        call(&self.session, IDLE, IDLE_PATH, IDLE, "GetIdletime", &())
            .and_then(|reply| reply.body().deserialize())
            .map(Duration::from_millis)
            .ok()
    }

    fn announces_changes(&mut self) -> bool {
        running(&self.system, UPOWER)
    }
}
