//! Runs the real binary against private D-Bus daemons with mock services.
//! Neither the host's buses nor its /sys are used. Needs `dbus-daemon`.

use autokeylight::{
    keyboard::{from_percent, to_percent},
    status::{Mode, Status},
};
use std::{
    collections::HashMap,
    fs,
    future::poll_fn,
    io::{BufRead, BufReader},
    path::PathBuf,
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use zbus::{
    Connection, Message, MessageStream, ObjectPath, OwnedVariant, Variant, block_on,
    connection::Builder, export::futures_core::Stream,
};

const LED: &str = "test::kbd_backlight";
const UPOWER_OBJECT: &str = "/org/freedesktop/UPower/KbdBacklight/testookbd_backlight";
const UPOWER_LEGACY: &str = "/org/freedesktop/UPower/KbdBacklight";
const GNOME: &str = "org.gnome.SettingsDaemon.Power";
const GNOME_PATH: &str = "/org/gnome/SettingsDaemon/Power";
const GNOME_KBD: &str = "org.gnome.SettingsDaemon.Power.Keyboard";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

struct State {
    lux: f64,
    unit: &'static str,
    claimed_by: Option<String>,
    active: bool,
    locked: bool,
    blank: bool,
    deny: bool,
    gnome_cache: u32,
    idle_ms: u64,
    brightness: PathBuf,
    /// For UPower to announce what GNOME had it write.
    system: Option<Connection>,
    /// Services that changed the hardware on AutoKeyLight's behalf.
    writes: Vec<&'static str>,
}

type Shared = Arc<Mutex<State>>;

struct Bus {
    daemon: Child,
    address: String,
}

impl Bus {
    fn start() -> Self {
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is needed for this test");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            daemon,
            address: address.trim().to_owned(),
        }
    }

    /// Serves `names` with `handler` until the bus goes away.
    fn mock(
        &self,
        names: &'static [&'static str],
        state: Shared,
        handler: fn(&Shared, &str, &str, &Message) -> Option<Reply>,
    ) -> Connection {
        let address = self.address.clone();
        let (ready, connection) = mpsc::channel();
        thread::spawn(move || {
            block_on(async {
                let bus = Builder::address(address.as_str()).build().await.unwrap();
                let mut stream = MessageStream::from(&bus);
                for name in names {
                    bus.request_name(*name).await.unwrap();
                }
                ready.send(bus.clone()).unwrap();
                while let Some(Ok(message)) =
                    poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await
                {
                    if message.message_type() != zbus::message::Type::MethodCall {
                        continue;
                    }
                    let header = message.header();
                    let path = header.path().unwrap().as_str();
                    let member = header.member().unwrap().as_str();
                    let Some(reply) = handler(&state, path, member, &message) else {
                        let error = "org.freedesktop.DBus.Error.AccessDenied";
                        bus.reply_error(&header, error, &"denied by the test")
                            .await
                            .unwrap();
                        continue;
                    };
                    for (path, interface, member, body) in reply.signals {
                        body.emit(&bus, path, interface, member).await;
                    }
                    match reply.body {
                        Body::Empty => bus.reply(&header, &()).await,
                        Body::Variant(value) => bus.reply(&header, &value).await,
                        Body::Map(map) => bus.reply(&header, &map).await,
                        Body::Paths(paths) => bus.reply(&header, &paths).await,
                        Body::U64(value) => bus.reply(&header, &value).await,
                        Body::Bool(value) => bus.reply(&header, &value).await,
                        Body::Level(..) => unreachable!(),
                    }
                    .unwrap();
                }
            });
        });
        connection.recv().unwrap()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

enum Body {
    Empty,
    Variant(OwnedVariant),
    Map(HashMap<&'static str, OwnedVariant>),
    Paths(Vec<ObjectPath<'static>>),
    U64(u64),
    Bool(bool),
    Level(i32, &'static str),
}

impl Body {
    async fn emit(self, bus: &Connection, path: &str, interface: &str, member: &str) {
        let Body::Level(value, source) = self else {
            unreachable!()
        };
        let body = (value, source);
        bus.emit_signal(None::<&str>, path, interface, member, &body)
            .await
            .unwrap();
    }
}

type Signal = (&'static str, &'static str, &'static str, Body);

struct Reply {
    body: Body,
    signals: Vec<Signal>,
}

fn reply(body: Body) -> Option<Reply> {
    Some(Reply {
        body,
        signals: Vec::new(),
    })
}

fn owned<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    value.into().try_into().unwrap()
}

/// Replaces the level in one step: unlike a file being rewritten, a sysfs
/// attribute is never seen empty.
fn set_hardware(state: &State, level: u32) {
    let new = state.brightness.with_file_name("new");
    fs::write(&new, format!("{level}\n")).unwrap();
    fs::rename(new, &state.brightness).unwrap();
}

fn write(state: &mut State, level: u32, by: &'static str) {
    set_hardware(state, level);
    state.writes.push(by);
}

fn upower_signal(path: &'static str, level: u32) -> Signal {
    (
        path,
        "org.freedesktop.UPower.KbdBacklight",
        "BrightnessChangedWithSource",
        Body::Level(level as i32, "external"),
    )
}

fn system(state: &Shared, path: &str, member: &str, message: &Message) -> Option<Reply> {
    let mut state = state.lock().unwrap();
    let body = message.body();
    match (path, member) {
        ("/net/hadess/SensorProxy", "GetAll") => reply(Body::Map(HashMap::from([
            ("HasAmbientLight", owned(true)),
            ("LightLevelUnit", owned(state.unit)),
            ("LightLevel", owned(state.lux)),
        ]))),
        (_, "ClaimLight") => {
            state.claimed_by = Some(message.header().sender().unwrap().to_string());
            reply(Body::Empty)
        }
        (_, "ReleaseLight") => {
            state.claimed_by = None;
            reply(Body::Empty)
        }
        ("/org/freedesktop/login1/session/auto", "GetAll") => {
            let seat = ("seat0", ObjectPath::try_from("/seat").unwrap());
            reply(Body::Map(HashMap::from([
                ("Active", owned(state.active)),
                ("Remote", owned(false)),
                ("Class", owned("user")),
                ("LockedHint", owned(state.locked)),
                ("Seat", owned(seat)),
            ])))
        }
        ("/org/freedesktop/login1/session/auto", "SetBrightness") if !state.deny => {
            let (subsystem, led, level): (String, String, u32) = body.deserialize().unwrap();
            assert_eq!((subsystem.as_str(), led.as_str()), ("leds", LED));
            write(&mut state, level, "logind");
            reply(Body::Empty)
        }
        (_, "EnumerateKbdBacklights") => reply(Body::Paths(vec![
            ObjectPath::try_from(UPOWER_OBJECT).unwrap(),
        ])),
        (UPOWER_OBJECT, "GetAll") => reply(Body::Map(HashMap::from([(
            "NativePath",
            owned(format!("/sys/devices/x/leds/{LED}")),
        )]))),
        (UPOWER_OBJECT, "SetBrightness") if !state.deny => {
            let level: i32 = body.deserialize().unwrap();
            write(&mut state, level as u32, "upower");
            Some(Reply {
                body: Body::Empty,
                signals: vec![upower_signal(UPOWER_OBJECT, level as u32)],
            })
        }
        _ => None,
    }
}

fn session(state: &Shared, _: &str, member: &str, message: &Message) -> Option<Reply> {
    let mut state = state.lock().unwrap();
    match member {
        "GetActive" => reply(Body::Bool(state.blank)),
        "GetIdletime" => reply(Body::U64(state.idle_ms)),
        "Get" => reply(Body::Variant(owned(to_percent(state.gnome_cache, 2)))),
        "Set" if !state.deny => {
            let body = message.body();
            let (_, name, value): (&str, &str, Variant<'_>) = body.deserialize().unwrap();
            assert_eq!(name, "Brightness");
            let percent = i32::try_from(value).unwrap();
            let level = from_percent(percent, 2);
            if state.gnome_cache != level {
                state.gnome_cache = level;
                write(&mut state, level, "gnome");
                let bus = state.system.clone().unwrap();
                // On the other bus, in no particular order to GNOME's signal.
                thread::spawn(move || {
                    let (path, interface, member, body) = upower_signal(UPOWER_LEGACY, level);
                    block_on(body.emit(&bus, path, interface, member));
                });
            }
            Some(Reply {
                body: Body::Empty,
                signals: vec![(
                    GNOME_PATH,
                    GNOME_KBD,
                    "BrightnessChanged",
                    Body::Level(percent, "set property"),
                )],
            })
        }
        _ => None,
    }
}

struct Desktop {
    state: Shared,
    system_bus: Bus,
    session_bus: Bus,
    system: Connection,
    session: Option<Connection>,
    daemon: Option<Child>,
    files: TempDir,
}

impl Desktop {
    fn new(gnome: bool) -> Self {
        let files = TempDir::new().unwrap();
        let led = files.path().join("sys/class/leds").join(LED);
        fs::create_dir_all(&led).unwrap();
        fs::create_dir_all(files.path().join("run")).unwrap();
        fs::write(led.join("max_brightness"), "2\n").unwrap();
        fs::write(led.join("brightness"), "0\n").unwrap();
        let config = files.path().join("config/autokeylight");
        fs::create_dir_all(&config).unwrap();
        // One second instead of five only to keep the test short.
        fs::write(config.join("config.toml"), "stability_seconds = 1").unwrap();
        let state = Arc::new(Mutex::new(State {
            lux: 30.0,
            unit: "lux",
            claimed_by: None,
            active: true,
            locked: false,
            blank: false,
            deny: false,
            gnome_cache: 0,
            idle_ms: 0,
            brightness: led.join("brightness"),
            system: None,
            writes: Vec::new(),
        }));
        let (system_bus, session_bus) = (Bus::start(), Bus::start());
        let system = system_bus.mock(
            &[
                "net.hadess.SensorProxy",
                "org.freedesktop.UPower",
                "org.freedesktop.login1",
            ],
            state.clone(),
            system,
        );
        state.lock().unwrap().system = Some(system.clone());
        let session = gnome.then(|| {
            let names = &[
                GNOME,
                "org.gnome.Mutter.IdleMonitor",
                "org.gnome.Shell.ScreenShield",
            ];
            session_bus.mock(names, state.clone(), session)
        });
        let mut desktop = Self {
            state,
            system_bus,
            session_bus,
            system,
            session,
            daemon: None,
            files,
        };
        desktop.start();
        desktop
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_autokeylight"));
        command
            .args(args)
            .env_clear()
            .env("DBUS_SYSTEM_BUS_ADDRESS", &self.system_bus.address)
            .env("DBUS_SESSION_BUS_ADDRESS", &self.session_bus.address)
            .env("XDG_CONFIG_HOME", self.files.path().join("config"))
            .env("XDG_RUNTIME_DIR", self.files.path().join("run"));
        command
    }

    fn daemon_command(&self) -> Command {
        let sysfs = self.files.path().join("sys");
        self.command(&["daemon", "--sysfs", sysfs.to_str().unwrap()])
    }

    fn start(&mut self) {
        self.daemon = Some(self.daemon_command().spawn().unwrap());
        self.wait("the service to start", |d| {
            d.command(&["status"]).output().unwrap().status.success()
        });
    }

    fn stop(&mut self) {
        let mut daemon = self.daemon.take().unwrap();
        daemon.kill().unwrap();
        daemon.wait().unwrap();
    }

    fn cli(&self, args: &[&str]) {
        assert!(self.command(args).status().unwrap().success(), "{args:?}");
    }

    fn status(&self) -> Status {
        let output = self.command(&["status", "--json"]).output().unwrap();
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn level(&self) -> u32 {
        let path = self.state.lock().unwrap().brightness.clone();
        fs::read_to_string(path).unwrap().trim().parse().unwrap()
    }

    fn writes(&self) -> Vec<&'static str> {
        self.state.lock().unwrap().writes.clone()
    }

    #[track_caller]
    fn wait(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Like iio-sensor-proxy, tells only the client that claimed the sensor.
    fn light(&self, lux: f64) {
        let client = {
            let mut state = self.state.lock().unwrap();
            state.lux = lux;
            state.claimed_by.clone()
        };
        let Some(client) = client else { return };
        let changed = HashMap::from([("LightLevel", Variant::from(lux))]);
        let body = ("net.hadess.SensorProxy", changed, Vec::<&str>::new());
        block_on(self.system.emit_signal(
            Some(client.as_str()),
            "/net/hadess/SensorProxy",
            PROPERTIES,
            "PropertiesChanged",
            &body,
        ))
        .unwrap();
    }

    /// The user picks a level in Quick Settings.
    fn quick_settings(&self, percent: i32) {
        let level = from_percent(percent, 2);
        {
            let mut state = self.state.lock().unwrap();
            state.gnome_cache = level;
            set_hardware(&state, level);
        }
        let (path, interface, member, body) = upower_signal(UPOWER_LEGACY, level);
        block_on(body.emit(&self.system, path, interface, member));
        let bus = self.session.as_ref().unwrap();
        let body = Body::Level(percent, "set property");
        block_on(body.emit(bus, GNOME_PATH, GNOME_KBD, "BrightnessChanged"));
    }

    fn sleep_signal(&self, sleeping: bool) {
        block_on(self.system.emit_signal(
            None::<&str>,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "PrepareForSleep",
            &sleeping,
        ))
        .unwrap();
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        if self.daemon.is_some() {
            self.stop();
        }
    }
}

#[test]
fn gnome_session() {
    let desktop = Desktop::new(true);
    desktop.wait("half brightness", |d| d.level() == 1);
    let status = desktop.status();
    assert_eq!(status.mode, Mode::Automatic);
    assert_eq!(status.sensor.as_deref(), Some("iio-sensor-proxy"));
    assert_eq!(status.keyboard.as_deref(), Some(LED));
    assert_eq!((status.level, status.max_level), (Some(1), Some(2)));
    assert_eq!(status.lux, Some(30.0));
    assert!(status.desktop_sync);

    desktop.light(5.0);
    desktop.wait("maximum", |d| d.level() == 2);
    assert_eq!(desktop.state.lock().unwrap().gnome_cache, 2);
    assert_eq!(desktop.writes(), ["gnome", "gnome"]);

    desktop.quick_settings(0);
    desktop.wait("the override", |d| d.status().mode == Mode::ManualOverride);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(desktop.level(), 0);
    desktop.light(30.0);
    desktop.wait("the end of the override", |d| d.level() == 1);
    assert_eq!(desktop.status().mode, Mode::Automatic);

    // A second instance has to give up.
    let second = desktop.daemon_command().output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already running"));
}

#[test]
fn pause_survives_a_restart_and_suspend_stops_writes() {
    let mut desktop = Desktop::new(true);
    desktop.wait("half brightness", |d| d.level() == 1);
    desktop.cli(&["pause"]);
    desktop.stop();
    desktop.start();
    desktop.light(5.0);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!((desktop.level(), desktop.status().mode), (1, Mode::Paused));
    desktop.cli(&["resume"]);
    desktop.wait("maximum", |d| d.level() == 2);

    desktop.sleep_signal(true);
    desktop.wait("suspend", |d| d.status().mode == Mode::Suspended);
    desktop.state.lock().unwrap().lux = 100.0;
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(desktop.level(), 2);
    desktop.sleep_signal(false);
    desktop.wait("off", |d| d.level() == 0);
}

/// GNOME's repeats alone change nothing; a detour both services report does.
#[test]
fn repeats_and_detours_are_told_apart() {
    let desktop = Desktop::new(true);
    desktop.wait("half brightness", |d| d.level() == 1);
    desktop.light(5.0);
    desktop.wait("maximum", |d| d.level() == 2);
    desktop.light(100.0);
    for percent in [50, 100, 50, 100] {
        let bus = desktop.session.as_ref().unwrap();
        let body = Body::Level(percent, "set property");
        block_on(body.emit(bus, GNOME_PATH, GNOME_KBD, "BrightnessChanged"));
    }
    desktop.wait("off", |d| d.level() == 0);
    assert_eq!(desktop.status().mode, Mode::Automatic);

    desktop.light(5.0);
    thread::sleep(Duration::from_millis(500));
    desktop.quick_settings(100);
    desktop.quick_settings(0);
    thread::sleep(Duration::from_millis(2500));
    let status = desktop.status();
    assert_eq!((desktop.level(), status.mode), (0, Mode::ManualOverride));
}

/// Checks the signals and properties of both lock indicators.
#[test]
fn locked_or_blank_screen_stops_writes() {
    let desktop = Desktop::new(true);
    desktop.wait("half brightness", |d| d.level() == 1);

    desktop.state.lock().unwrap().locked = true;
    let changed = HashMap::from([("LockedHint", Variant::from(true))]);
    let body = (
        "org.freedesktop.login1.Session",
        changed,
        Vec::<&str>::new(),
    );
    block_on(desktop.system.emit_signal(
        None::<&str>,
        "/org/freedesktop/login1/session/_33",
        PROPERTIES,
        "PropertiesChanged",
        &body,
    ))
    .unwrap();
    desktop.wait("the lock", |d| d.status().mode == Mode::Locked);

    // The lock screen wakes up and goes blank again, then unlocks.
    let blank = |active: bool, locked: bool| {
        {
            let mut state = desktop.state.lock().unwrap();
            state.blank = active;
            state.locked = locked;
        }
        block_on(desktop.session.as_ref().unwrap().emit_signal(
            None::<&str>,
            "/org/gnome/ScreenSaver",
            "org.gnome.ScreenSaver",
            "ActiveChanged",
            &active,
        ))
        .unwrap();
    };
    desktop.light(5.0);
    blank(true, false);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!((desktop.level(), desktop.status().mode), (1, Mode::Locked));
    blank(false, false);
    desktop.wait("maximum", |d| d.level() == 2);
}

#[test]
fn a_second_keyboard_is_noticed_through_upower() {
    let desktop = Desktop::new(true);
    desktop.wait("half brightness", |d| d.level() == 1);
    let leds = desktop.files.path().join("sys/class/leds");
    let other = leds.join("usb::kbd_backlight");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("max_brightness"), "2").unwrap();
    fs::write(other.join("brightness"), "0").unwrap();
    let signal = |member| {
        let path = ObjectPath::try_from(UPOWER_OBJECT).unwrap();
        block_on(desktop.system.emit_signal(
            None::<&str>,
            "/org/freedesktop/UPower",
            "org.freedesktop.UPower",
            member,
            &path,
        ))
        .unwrap();
    };
    signal("DeviceAdded");
    desktop.wait("the error", |d| d.status().mode == Mode::Blocked);
    desktop.light(5.0);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(desktop.level(), 1);
    fs::remove_dir_all(&other).unwrap();
    signal("DeviceRemoved");
    desktop.wait("maximum", |d| d.level() == 2);
}

#[test]
fn without_gnome_upower_is_used_and_denial_is_reported() {
    let desktop = Desktop::new(false);
    desktop.wait("half brightness", |d| d.level() == 1);
    assert_eq!(desktop.writes(), ["upower"]);
    assert!(!desktop.status().desktop_sync);

    desktop.state.lock().unwrap().deny = true;
    desktop.light(5.0);
    desktop.wait("the error", |d| d.status().mode == Mode::Blocked);
    let status = desktop.status();
    assert!(
        status.errors[0].contains("denied by the test"),
        "{status:?}"
    );
    assert_eq!((status.level, desktop.level()), (Some(1), 1));
    desktop.state.lock().unwrap().deny = false;
    desktop.wait("recovery", |d| d.level() == 2);
}

#[test]
fn vendor_units_fall_back_to_iio() {
    let desktop = Desktop::new(false);
    desktop.wait("half brightness", |d| d.level() == 1);
    let device = desktop.files.path().join("sys/bus/iio/devices/iio:device0");
    fs::create_dir_all(&device).unwrap();
    fs::write(device.join("in_illuminance_raw"), "50").unwrap();
    fs::write(device.join("in_illuminance_scale"), "0.1").unwrap();
    desktop.state.lock().unwrap().unit = "vendor";
    desktop.light(9999.0);
    desktop.wait("the IIO sensor", |d| d.status().lux == Some(5.0));
    desktop.wait("maximum", |d| d.level() == 2);
}

#[test]
fn lost_bus_ends_the_service() {
    let mut desktop = Desktop::new(false);
    desktop.system_bus.daemon.kill().unwrap();
    let mut daemon = desktop.daemon.take().unwrap();
    assert!(!daemon.wait().unwrap().success());
}

#[test]
fn bad_configuration_is_explained() {
    let mut desktop = Desktop::new(false);
    desktop.stop();
    let config = desktop.files.path().join("config/autokeylight/config.toml");
    fs::write(config, "colour = 'red'").unwrap();
    let daemon = desktop.daemon_command().output().unwrap();
    assert_eq!(daemon.status.code(), Some(78));
    let status = desktop.command(&["status"]).output().unwrap();
    assert!(!status.status.success());
    let text = String::from_utf8_lossy(&status.stderr);
    assert!(
        text.contains("not running") && text.contains("colour"),
        "{text}"
    );
}
