//! Edge cases beyond the acceptance checks.

mod common;

use autokeylight::{config::Config, controller::Event, fault::FaultKind, status::Mode};
use common::{LED, Laptop, fault};
use std::{fs, time::Duration};

// --- sensor ---------------------------------------------------------------

struct Iio(Laptop);

impl Iio {
    fn new() -> Self {
        let laptop = Laptop::new(0.0);
        laptop.world.borrow_mut().proxy = Some(fault(FaultKind::Unavailable, "proxy is off"));
        Self(laptop)
    }

    fn file(self, path: &str, value: &str) -> Self {
        let path = {
            let world = self.0.world.borrow();
            world.sysfs.path().join("bus/iio/devices").join(path)
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
        self
    }

    #[track_caller]
    fn lux(mut self, expected: f64) {
        self.0.run(1.0);
        let lux = self.0.status().lux.expect("no reading");
        assert!((lux - expected).abs() < 1e-9, "{lux}");
    }

    #[track_caller]
    fn refused(mut self, reason: &str) {
        self.0.run(20.0);
        let status = self.0.status();
        assert_eq!((status.mode, status.lux), (Mode::Blocked, None));
        let error = &status.errors[0];
        assert!(error.contains(reason), "{error}");
        // While no sensor can be opened, both attempts are explained.
        if error.starts_with("no usable light sensor") {
            assert!(error.contains("proxy is off"), "{error}");
        }
        assert!(self.0.writes().is_empty());
    }
}

#[test]
fn raw_values_use_offset_before_scale() {
    Iio::new()
        .file("iio:device0/in_illuminance_raw", "100")
        .file("iio:device0/in_illuminance_offset", "50")
        .file("iio:device0/in_illuminance_scale", "0.2")
        .lux(30.0);
}

#[test]
fn processed_values_are_not_scaled_again() {
    Iio::new()
        .file("iio:device0/in_illuminance_input", "30.5")
        .file("iio:device0/in_illuminance_raw", "305")
        .file("iio:device0/in_illuminance_scale", "0.1")
        .lux(30.5);
}

#[test]
fn indexed_channels_can_share_the_scale() {
    Iio::new()
        .file("iio:device3/in_illuminance0_raw", "40")
        .file("iio:device3/in_illuminance_scale", "0.5")
        .lux(20.0);
}

#[test]
fn unusable_sensors_are_refused() {
    Iio::new().refused("no IIO light sensor");
    Iio::new()
        .file("iio:device0/in_illuminance_raw", "300")
        .refused("no scale");
    Iio::new()
        .file("iio:device0/in_illuminance_raw", "300")
        .file("iio:device0/in_illuminance_scale", "0")
        .refused("invalid scale");
    Iio::new()
        .file("iio:device0/in_intensity_both_raw", "300")
        .file("iio:device0/in_intensity_scale", "0.1")
        .refused("no IIO light sensor");
    for value in ["", "abc", "nan", "inf"] {
        Iio::new()
            .file("iio:device0/in_illuminance_input", value)
            .refused("does not contain a number");
    }
    Iio::new()
        .file("iio:device0/in_illuminance_input", "-1")
        .refused("invalid value");
}

#[test]
fn several_sensors_are_ambiguous_unless_configured() {
    let two = |laptop: Iio| {
        laptop
            .file("iio:device0/in_illuminance_input", "5")
            .file("iio:device1/in_illuminance_input", "30")
    };
    two(Iio::new()).refused("set iio_device");
    let config = Config {
        iio_device: Some("iio:device1".into()),
        ..Config::default()
    };
    let laptop = Laptop::with(0.0, 2, 0, config);
    laptop.world.borrow_mut().proxy = Some(fault(FaultKind::Unavailable, "proxy is off"));
    two(Iio(laptop)).lux(30.0);
}

#[test]
fn zero_lux_is_valid_and_bad_proxy_values_are_not() {
    let mut dark = Laptop::new(0.0);
    dark.run(6.0);
    assert_eq!((dark.level(), dark.status().lux), (2, Some(0.0)));
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        let mut laptop = Laptop::new(5.0);
        laptop.run(3.0);
        laptop.world.borrow_mut().proxy_override = Some(bad);
        laptop.event(Event::Light);
        laptop.run(20.0);
        assert!(laptop.writes().is_empty(), "{bad}");
        assert_eq!(laptop.mode(), Mode::Blocked);
        laptop.world.borrow_mut().proxy_override = None;
        laptop.run(66.0);
        assert_eq!(laptop.level(), 2, "no recovery after {bad}");
    }
}

#[test]
fn steady_sensor_without_events_still_works() {
    let mut laptop = Laptop::new(50.0);
    laptop.run(300.0);
    assert_eq!(laptop.status().lux, Some(50.0));
    laptop.hold(5.0, 6.0);
    assert_eq!(laptop.level(), 2);
}

#[test]
fn a_sensor_that_dies_silently_is_noticed() {
    let mut laptop = Laptop::new(50.0);
    laptop.run(5.0);
    laptop.world.borrow_mut().proxy = Some(fault(FaultKind::Unavailable, "gone"));
    laptop.run(11.0);
    assert_eq!(laptop.status().lux, None);
}

#[test]
fn noise_around_every_threshold_is_quiet() {
    for (start, a, b) in [(5.0, 14.9, 19.9), (30.0, 39.9, 40.1), (70.0, 59.9, 60.1)] {
        let mut laptop = Laptop::new(start);
        laptop.run(6.0);
        let before = laptop.writes();
        for _ in 0..100 {
            laptop.hold(a, 0.7);
            laptop.hold(b, 0.7);
        }
        assert_eq!(laptop.writes(), before, "noise {a}..{b}");
    }
}

#[test]
fn hold_band_cancels_a_pending_change() {
    let mut laptop = Laptop::new(70.0);
    laptop.run(6.0);
    laptop.hold(30.0, 4.0);
    laptop.hold(50.0, 1.0);
    laptop.hold(30.0, 4.0);
    assert!(laptop.writes().is_empty());
}

// --- keyboard ---------------------------------------------------------------

fn led_file(laptop: &Laptop, name: &str, file: &str, value: &str) {
    let path = laptop.world.borrow().led().with_file_name(name);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join(file), value).unwrap();
}

#[track_caller]
fn blocked(laptop: &mut Laptop, reason: &str) {
    laptop.run(20.0);
    let status = laptop.status();
    assert_eq!(status.mode, Mode::Blocked);
    assert!(status.errors[0].contains(reason), "{:?}", status.errors);
    assert!(laptop.world.borrow().attempts.is_empty());
}

#[test]
fn unusable_keyboards_are_refused() {
    let mut missing = Laptop::new(5.0);
    fs::remove_dir_all(missing.world.borrow().led()).unwrap();
    led_file(&missing, "input3::capslock", "brightness", "0");
    led_file(&missing, "input3::capslock", "max_brightness", "1");
    // Restore a readable level for the simulated sensor only.
    missing.world.borrow_mut().proxy_override = Some(5.0);
    missing.run(20.0);
    let status = missing.controller.status(missing.world.borrow().now);
    assert!(status.errors[0].contains("no keyboard backlight found"));

    let mut fixed = Laptop::new(5.0);
    led_file(&fixed, LED, "max_brightness", "0");
    blocked(&mut fixed, "no adjustable brightness");

    let mut rgb = Laptop::new(5.0);
    led_file(&rgb, LED, "multi_intensity", "0 0 0");
    blocked(&mut rgb, "RGB");

    let mut broken = Laptop::new(5.0);
    led_file(&broken, LED, "max_brightness", "many");
    blocked(&mut broken, "does not contain a brightness level");
}

#[test]
fn configured_keyboard_resolves_ambiguity_without_using_gnome() {
    let config = Config {
        keyboard: Some(LED.into()),
        ..Config::default()
    };
    let mut laptop = Laptop::with(5.0, 2, 0, config);
    led_file(&laptop, "usb::kbd_backlight", "brightness", "0");
    led_file(&laptop, "usb::kbd_backlight", "max_brightness", "9");
    laptop.run(6.0);
    assert_eq!(laptop.level(), 2);
    // GNOME may control the other keyboard, so it must not have been asked.
    assert_eq!(laptop.world.borrow().gnome.as_ref().unwrap().cache, 0);
    assert!(!laptop.status().desktop_sync);
}

#[test]
fn choice_made_during_a_write_wins() {
    let mut laptop = Laptop::new(5.0);
    laptop.world.borrow_mut().interfere = Some(|world| world.quick_settings(50));
    laptop.run(30.0);
    laptop.assert_everywhere(1);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
    assert_eq!(laptop.writes(), [2]);
}

#[test]
fn returning_to_the_previous_level_during_a_write_is_also_a_choice() {
    let mut laptop = Laptop::with(5.0, 2, 1, Config::default());
    laptop.world.borrow_mut().interfere = Some(|world| {
        // GNOME finished our request, then handled the user's.
        world.gnome.as_mut().unwrap().cache = 2;
        world.quick_settings(50);
    });
    laptop.run(30.0);
    laptop.assert_everywhere(1);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
}

// --- manual control -----------------------------------------------------------

#[test]
fn hold_band_does_not_end_a_manual_choice() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.user(|world| world.quick_settings(0));
    laptop.hold(50.0, 30.0);
    laptop.hold(30.0, 30.0);
    assert_eq!((laptop.level(), laptop.mode()), (0, Mode::ManualOverride));
    laptop.resume();
    laptop.run(6.0);
    assert_eq!((laptop.level(), laptop.mode()), (1, Mode::Automatic));
}

#[test]
fn choice_during_a_countdown_cancels_it() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.hold(5.0, 3.0);
    laptop.user(|world| world.quick_settings(0));
    laptop.run(60.0);
    assert_eq!(laptop.level(), 0);
    laptop.hold(30.0, 6.0);
    assert_eq!(laptop.level(), 1);
}

#[test]
fn choice_before_the_first_reading_is_kept() {
    let mut laptop = Laptop::new(5.0);
    laptop.world.borrow_mut().proxy = Some(fault(FaultKind::Unavailable, "starting"));
    laptop.run(1.0);
    laptop.user(|world| world.quick_settings(50));
    laptop.run(2.0);
    laptop.world.borrow_mut().proxy = None;
    laptop.event(Event::SensorService);
    laptop.run(60.0);
    assert_eq!(laptop.level(), 1);
    laptop.hold(100.0, 6.0);
    assert_eq!(laptop.level(), 0);
}

#[test]
fn choosing_the_level_automation_wrote_earlier_counts() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.user(|world| world.quick_settings(0));
    laptop.run(5.0);
    laptop.user(|world| world.quick_settings(50));
    laptop.run(30.0);
    laptop.assert_everywhere(1);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
}

#[test]
fn other_programs_count_as_the_user() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.user(|world| world.set_hardware(2)); // e.g. brightnessctl, unannounced
    laptop.run(60.0);
    assert_eq!((laptop.level(), laptop.mode()), (2, Mode::ManualOverride));
    // The next automatic change repairs GNOME's stale view.
    laptop.hold(100.0, 6.0);
    laptop.assert_everywhere(0);
}

#[test]
fn manual_choice_survives_suspend() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.user(|world| world.quick_settings(0));
    laptop.run(3.0);
    laptop.event(Event::Sleep(true));
    laptop.event(Event::Sleep(false));
    laptop.run(60.0);
    assert_eq!((laptop.level(), laptop.mode()), (0, Mode::ManualOverride));
}

#[test]
fn changes_while_paused_do_not_linger_as_a_choice() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.pause();
    laptop.user(|world| world.quick_settings(0));
    laptop.run(5.0);
    laptop.resume();
    laptop.run(6.0);
    assert_eq!((laptop.level(), laptop.mode()), (1, Mode::Automatic));
}

// --- GNOME idle dimming ---------------------------------------------------------

#[test]
fn idle_dimming_is_not_a_manual_choice() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.user(|world| world.gnome_idle(true));
    laptop.run(120.0);
    assert_eq!((laptop.level(), laptop.mode()), (0, Mode::DesktopIdle));
    laptop.user(|world| world.gnome_idle(false));
    laptop.run(10.0);
    assert_eq!((laptop.level(), laptop.mode()), (2, Mode::Automatic));
    assert_eq!(laptop.writes(), [2]);
}

#[test]
fn locking_the_screen_right_after_input_is_dimming_too() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.user(|world| {
        world.idle = Duration::ZERO; // Super+L
        world.lock(true);
        world.gnome_idle(true);
    });
    laptop.run(600.0);
    assert_eq!((laptop.level(), laptop.mode()), (0, Mode::DesktopIdle));
    assert_eq!(laptop.writes(), [2]);
}

#[test]
fn own_confirmation_arriving_after_dimming_is_not_a_choice() {
    let mut laptop = Laptop::new(5.0);
    laptop.world.borrow_mut().hold_notifications = true;
    laptop.run(5.0);
    assert_eq!(laptop.writes(), [2]);
    laptop.user(|world| world.gnome_idle(true));
    let held: Vec<_> = laptop.world.borrow_mut().held.drain(..).collect();
    laptop.world.borrow_mut().hold_notifications = false;
    for event in held {
        laptop.event(event);
    }
    laptop.run(10.0);
    assert_eq!((laptop.level(), laptop.mode()), (0, Mode::DesktopIdle));
}

#[test]
fn stale_off_restored_after_idle_is_corrected() {
    // The keyboard is already off when GNOME dims, so that goes unnoticed.
    let mut laptop = Laptop::new(100.0);
    laptop.run(6.0);
    laptop.user(|world| world.gnome_idle(true));
    laptop.hold(5.0, 60.0);
    laptop.user(|world| world.gnome_idle(false));
    for _ in 0..12 {
        laptop.run(1.0);
        laptop.user(|world| world.idle = Duration::ZERO); // typing
    }
    laptop.assert_everywhere(2);
    assert_eq!(laptop.mode(), Mode::Automatic);
}

#[test]
fn stale_level_restored_after_idle_is_corrected() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.user(|world| world.gnome_idle(true));
    laptop.hold(5.0, 5.0);
    laptop.hold(100.0, 300.0);
    laptop.user(|world| world.gnome_idle(false));
    laptop.run(8.0);
    laptop.assert_everywhere(0);
    assert_eq!(laptop.mode(), Mode::Automatic);
}

#[test]
fn manual_choice_survives_idle_dimming() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.user(|world| world.quick_settings(50));
    laptop.run(5.0);
    laptop.user(|world| world.gnome_idle(true));
    laptop.run(60.0);
    laptop.user(|world| world.gnome_idle(false));
    laptop.run(30.0);
    assert_eq!((laptop.level(), laptop.mode()), (1, Mode::ManualOverride));
}

// --- session ---------------------------------------------------------------------

#[test]
fn inactive_session_is_left_alone() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(3.0);
    laptop.world.borrow_mut().session.active = false;
    laptop.event(Event::Session);
    laptop.run(60.0);
    assert_eq!((laptop.writes(), laptop.mode()), (vec![], Mode::Inactive));
    assert_eq!(laptop.world.borrow().claims, 0);
    laptop.world.borrow_mut().session.active = true;
    laptop.world.borrow_mut().room = 30.0;
    laptop.event(Event::Session);
    laptop.run(5.3);
    assert_eq!(laptop.writes(), [1]);
}

#[test]
fn session_is_checked_again_right_before_writing() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(3.0);
    laptop.world.borrow_mut().session.active = false; // signal not delivered yet
    laptop.run(10.0);
    assert!(laptop.world.borrow().attempts.is_empty());
}

// --- glow -------------------------------------------------------------------------

/// Whatever the keyboard adds to the sensor, the controller has to come to
/// rest, and must still switch off once the room itself is bright.
fn settles(glow: fn(u32) -> f64) {
    settles_with(glow, 0.0, 5.0);
}

fn settles_with(glow: fn(u32) -> f64, lag: f64, stability: f64) {
    // More time only for sensors or settings slower than the usual ones.
    let extra = (lag + stability - 5.0).max(0.0);
    for room in (0..70).step_by(3) {
        let case = format!("room {room}, lag {lag}, stability {stability}");
        let config = Config {
            stability_seconds: stability,
            ..Config::default()
        };
        let mut laptop = Laptop::with(room as f64, 2, 0, config);
        laptop.user(|world| {
            world.glow = glow;
            world.lag = Duration::from_secs_f64(lag);
        });
        laptop.run(120.0 + 6.0 * extra);
        let settled = laptop.writes();
        assert!(settled.len() <= 6, "{case}: {settled:?}");
        laptop.run(600.0);
        assert_eq!(laptop.writes(), settled, "{case}: kept toggling");
        laptop.hold(200.0, 30.0 + 3.0 * extra);
        assert_eq!(laptop.level(), 0, "{case}: not off");
    }
}

macro_rules! glow_settles {
    ($($name:ident: $glow:expr;)*) => {$(
        #[test]
        fn $name() {
            settles($glow);
        }
    )*};
}

glow_settles! {
    glow_of_3_lux_per_level_settles: |level| 3.0 * level as f64;
    glow_of_8_lux_per_level_settles: |level| 8.0 * level as f64;
    glow_of_15_lux_per_level_settles: |level| 15.0 * level as f64;
    glow_of_27_lux_per_level_settles: |level| 27.5 * level as f64;
    glow_of_60_lux_per_level_settles: |level| 60.0 * level as f64;
    glow_of_100_lux_at_any_level_settles: |level| if level > 0 { 100.0 } else { 0.0 };
}

/// Sensor response times and stability settings, including a stability time
/// shorter than the response.
macro_rules! slow_glow_settles {
    ($($name:ident: $lag:expr, $stability:expr;)*) => {$(
        #[test]
        fn $name() {
            settles_with(|level| 8.0 * level as f64, $lag, $stability);
            settles_with(|level| 27.5 * level as f64, $lag, $stability);
            settles_with(|level| if level > 0 { 55.0 } else { 0.0 }, $lag, $stability);
        }
    )*};
}

slow_glow_settles! {
    glow_with_stability_1_and_no_lag_settles: 0.0, 1.0;
    glow_with_stability_1_and_lag_1_settles: 1.0, 1.0;
    glow_with_stability_1_and_lag_3_settles: 3.0, 1.0;
    glow_with_stability_2_and_lag_8_settles: 8.0, 2.0;
    glow_with_stability_5_and_lag_1_settles: 1.0, 5.0;
    glow_with_stability_5_and_lag_3_settles: 3.1, 5.0;
    glow_with_stability_5_and_lag_6_settles: 6.0, 5.0;
    glow_with_stability_5_and_lag_9_settles: 9.0, 5.0;
    glow_with_stability_60_and_lag_4_settles: 4.0, 60.0;
}

#[test]
fn reviewed_delayed_glow_is_bounded() {
    let mut laptop = Laptop::new(10.0);
    laptop.run(5.1);
    for _ in 0..8 {
        let lux = if laptop.level() == 0 { 10.0 } else { 65.0 };
        laptop.run(3.1);
        laptop.hold(lux, 5.1);
    }
    assert!(laptop.writes().len() <= 3, "{:?}", laptop.writes());
}

/// Slow, strong and irregular feedback: it may take a few more cycles, but
/// then it has to stop for good, and real light must still get through.
#[test]
fn unlearnable_feedback_is_damped() {
    let slow: fn(u32) -> f64 = |level| 27.5 * level as f64;
    let strong: fn(u32) -> f64 = |level| 400.0 * level as f64;
    let irregular = [5.0, 30.0, 12.0, 21.0, 8.0];
    for (lags, glow, stability_seconds, most) in [
        (&[25.0][..], slow, 5.0, 5),
        (&[25.0], slow, 1.0, 5),
        (&[60.0], slow, 5.0, 5),
        (&[90.0], slow, 5.0, 5),
        (&[0.0], strong, 5.0, 5),
        (&[0.0], strong, 1.0, 5),
        (&[0.0], strong, 60.0, 5),
        (&irregular, slow, 5.0, 12),
        (&irregular, slow, 1.0, 12),
    ] {
        let case = format!("lags {lags:?}, stability {stability_seconds}");
        let config = Config {
            stability_seconds,
            ..Config::default()
        };
        let mut laptop = Laptop::with(10.0, 2, 0, config);
        laptop.user(|world| {
            world.glow = glow;
            world.lag = Duration::from_secs_f64(lags[0]);
            world.lags = lags.iter().map(|&s| Duration::from_secs_f64(s)).collect();
        });
        laptop.run(1200.0);
        let writes = laptop.writes();
        assert!(writes.len() <= most, "{case}: {writes:?}");
        assert_eq!(laptop.level(), 2, "{case}: dark room");
        laptop.run(7200.0);
        assert_eq!(laptop.writes(), writes, "{case}: kept toggling");
        // The room gets bright by itself: the usual response, and no return.
        laptop.hold(900.0, stability_seconds + 1.0);
        assert_eq!(laptop.level(), 0, "{case}: real light ignored");
        laptop.run(600.0);
        assert_eq!(laptop.writes().len(), writes.len() + 1, "{case}");
    }
}

/// Random rooms, keyboards, sensors and settings; the same ones every time.
/// Slow and gradual sensors may take up to an hour of ever rarer attempts, but
/// then nothing may change any more. `part` allows running them side by side.
fn random_feedback_settles(part: u64) {
    let failures: Vec<_> = (0..60)
        .filter_map(|case| random_feedback(part, case).err())
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn random_feedback(part: u64, case: u64) -> Result<(), String> {
    {
        // SplitMix64
        let mut state = (part * 1000 + case).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut random = |low: f64, high: f64| {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            low + (high - low) * ((z ^ (z >> 31)) as f64 / u64::MAX as f64)
        };
        let max = [1, 2, 3, 255][random(0.0, 3.99) as usize];
        let full = random(0.0, 140.0);
        let lag = random(0.0, 1.0).powi(3) * 60.0;
        let smoothing = [0.0, 0.0, random(0.5, 12.0)][random(0.0, 2.99) as usize];
        let room = random(0.0, 80.0);
        let stability_seconds = [1.0, 2.0, 5.0, 5.0, 20.0][random(0.0, 4.99) as usize];
        let noise: Vec<f64> = (0..997).map(|_| random(-0.7, 0.7)).collect();
        let what = format!(
            "part {part}, case {case}: max {max}, glow {full:.0}, lag {lag:.1}, \
             smoothing {smoothing:.1}, room {room:.1}, stability {stability_seconds}"
        );
        let config = Config {
            stability_seconds,
            ..Config::default()
        };
        let mut laptop = Laptop::with(room, max, 0, config);
        laptop.user(|world| {
            world.full_glow = full;
            world.lag = Duration::from_secs_f64(lag);
            world.smoothing = smoothing;
            world.noise = noise;
        });
        laptop.run(3600.0);
        let writes = laptop.writes();
        if writes.len() > 30 {
            return Err(format!("{what}: {writes:?}"));
        }
        laptop.run(3600.0);
        if laptop.writes() != writes {
            return Err(format!("{what}: kept toggling"));
        }
        laptop.hold(900.0, 60.0);
        if laptop.level() != 0 {
            return Err(format!("{what}: real light ignored"));
        }
        laptop.hold(room, 3600.0);
        let back = laptop.writes().len();
        laptop.run(3600.0);
        if laptop.writes().len() != back {
            return Err(format!("{what}: toggling again"));
        }
    }
    Ok(())
}

#[test]
fn random_feedback_settles_1() {
    random_feedback_settles(1);
}

#[test]
fn random_feedback_settles_2() {
    random_feedback_settles(2);
}

#[test]
fn random_feedback_settles_3() {
    random_feedback_settles(3);
}

#[test]
fn random_feedback_settles_4() {
    random_feedback_settles(4);
}

#[test]
fn gradual_sensors_settle_too() {
    for smoothing in [1.0, 4.0, 15.0] {
        for room in [2.0, 10.0, 25.0, 35.0] {
            let case = format!("smoothing {smoothing}, room {room}");
            let mut laptop = Laptop::new(room);
            laptop.user(|world| {
                world.glow = |level| 27.5 * level as f64;
                world.smoothing = smoothing;
            });
            laptop.run(1200.0);
            let writes = laptop.writes();
            assert!(writes.len() <= 8, "{case}: {writes:?}");
            laptop.run(3600.0);
            assert_eq!(laptop.writes(), writes, "{case}: kept toggling");
            laptop.hold(300.0, 120.0);
            assert_eq!(laptop.level(), 0, "{case}: real light ignored");
        }
    }
}

/// Without any glow, each change of the room gets the normal response, no
/// matter how often it changed before.
#[test]
fn independent_light_changes_are_never_delayed() {
    for period in [7.0, 20.0, 45.0] {
        let mut laptop = Laptop::new(5.0);
        laptop.run(20.0);
        for round in 0..8 {
            laptop.hold(400.0, 5.2);
            assert_eq!(laptop.level(), 0, "period {period}, round {round}");
            laptop.run(period - 5.2);
            laptop.hold(5.0, 5.2);
            assert_eq!(laptop.level(), 2, "period {period}, round {round}");
            laptop.run(period - 5.2);
        }
    }
}

/// Moderate light, irregular as in reality. After any calm period a change
/// gets the normal response, both ways.
#[test]
fn history_does_not_delay_a_later_change() {
    for (bright, periods) in [
        (400.0, [20.0, 20.0, 20.0]),
        (100.0, [20.0, 20.0, 20.0]),
        (100.0, [9.0, 14.0, 31.0]),
        (70.0, [6.0, 6.0, 6.0]),
    ] {
        for calm in [60.0, 1800.0] {
            let case = format!("{bright} lux, {periods:?}, calm {calm}");
            let mut laptop = Laptop::new(5.0);
            laptop.run(20.0);
            for period in periods {
                laptop.hold(bright, period);
                laptop.hold(5.0, period);
            }
            laptop.run(calm);
            assert_eq!(laptop.level(), 2, "{case}");
            laptop.hold(bright, 5.2);
            assert_eq!(laptop.level(), 0, "{case}: delayed");
        }
    }
}

/// The one ambiguous case: a lamp switched with the same delay after the
/// keyboard, several times. It is mistaken for glow, but the experiment
/// finds out, and the mistake is not repeated.
#[test]
fn lamp_in_step_with_the_keyboard_is_found_out() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(5.0); // on
    laptop.run(3.0);
    laptop.hold(100.0, 5.1); // off
    laptop.run(3.0);
    laptop.hold(5.0, 5.1); // on
    laptop.run(3.0);
    laptop.hold(100.0, 70.0);
    assert_eq!(laptop.level(), 0, "longer than the experiment takes");
    let writes = laptop.writes();
    laptop.run(3600.0);
    assert_eq!(laptop.writes(), writes);
    laptop.hold(5.0, 60.0);
    laptop.hold(100.0, 5.2);
    assert_eq!(laptop.level(), 0);
}

/// Covering the sensor with a hand looks much like glow. Whatever is learned
/// from it must not keep the keyboard on in a bright room.
#[test]
fn covering_the_sensor_by_hand_does_not_teach_a_glow() {
    for reaction in [0.5, 1.5, 4.0, 7.0] {
        for bright in [100.0, 300.0] {
            let mut laptop = Laptop::new(bright);
            laptop.run(6.0);
            for _ in 0..3 {
                laptop.hold(2.0, 5.1 + reaction);
                laptop.hold(bright, 5.1 + reaction);
            }
            laptop.hold(2.0, 20.0);
            laptop.hold(bright, 45.0);
            assert_eq!(laptop.level(), 0, "reaction {reaction}, {bright} lux");
        }
    }
}

#[test]
fn lamp_switched_on_right_after_the_keyboard_still_counts() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(5.2);
    assert_eq!(laptop.level(), 2);
    laptop.hold(80.0, 6.0);
    assert_eq!(laptop.level(), 0);
    laptop.hold(5.0, 6.0);
    assert_eq!(laptop.level(), 2);
}

// --- agreement with GNOME ----------------------------------------------------------

#[test]
fn stale_menu_is_corrected_when_the_hardware_already_matches() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.user(|world| world.set_hardware(0)); // unannounced
    laptop.run(10.0);
    assert!(!laptop.status().desktop_sync, "the menu still shows 50 %");
    laptop.hold(70.0, 10.0);
    laptop.assert_everywhere(0);
    let status = laptop.status();
    assert!(status.desktop_sync);
    assert_eq!(status.mode, Mode::Automatic);
    let writes = laptop.writes();
    laptop.run(300.0);
    assert_eq!(laptop.writes(), writes, "wrote again although all agree");
}

#[test]
fn no_write_when_hardware_and_menu_already_match() {
    let mut laptop = Laptop::new(100.0);
    laptop.run(60.0);
    laptop.assert_everywhere(0);
    assert!(laptop.world.borrow().attempts.is_empty());
}

#[test]
fn correcting_the_menu_takes_a_single_write() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.user(|world| world.set_hardware(0));
    laptop.run(10.0);
    laptop.hold(70.0, 600.0);
    laptop.assert_everywhere(0);
    assert_eq!(laptop.writes(), [1, 0]);
    assert_eq!(laptop.world.borrow().attempts.len(), 2);
}

#[test]
fn failure_to_correct_the_menu_is_reported() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.user(|world| {
        world.set_hardware(0);
        world.deny = Some(fault(FaultKind::Permission, "write denied"));
    });
    laptop.run(10.0);
    laptop.hold(70.0, 10.0);
    let status = laptop.status();
    assert_eq!((status.mode, status.desktop_sync), (Mode::Blocked, false));
    laptop.user(|world| world.deny = None);
    laptop.run(61.0);
    laptop.assert_everywhere(0);
    assert_eq!(laptop.mode(), Mode::Automatic);
}

/// GNOME's settings daemon goes away just after the level changed.
#[test]
fn change_without_a_witness_is_a_choice() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.user(|world| {
        world.upower_only(0);
    });
    laptop.run(0.5);
    laptop.user(|world| world.gnome = None);
    laptop.run(3.0);
    assert_eq!((laptop.level(), laptop.mode()), (0, Mode::ManualOverride));
}

// --- rapid choices ------------------------------------------------------------------

#[test]
fn on_and_off_at_once_is_a_choice() {
    let mut laptop = Laptop::new(10.0);
    laptop.run(4.8);
    laptop.user(|world| {
        world.quick_settings(100);
        world.quick_settings(0);
    });
    laptop.run(8.0);
    laptop.assert_everywhere(0);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
}

#[test]
fn on_and_off_at_once_counts_after_automation_used_the_same_levels() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.hold(100.0, 6.0);
    assert_eq!(laptop.writes(), [2, 0]);
    laptop.hold(5.0, 4.8);
    laptop.user(|world| {
        world.quick_settings(100);
        world.quick_settings(0);
    });
    laptop.run(8.0);
    laptop.assert_everywhere(0);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
}

#[test]
fn single_choice_of_a_level_automation_used_is_not_mistaken_for_dimming() {
    let mut laptop = Laptop::new(100.0);
    laptop.world.borrow_mut().set_hardware(1);
    laptop.world.borrow_mut().gnome.as_mut().unwrap().cache = 1;
    laptop.run(6.0);
    laptop.hold(5.0, 6.0);
    assert_eq!(laptop.writes(), [0, 2]);
    laptop.user(|world| world.quick_settings(0));
    laptop.run(3.0);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
}

#[test]
fn old_confirmations_do_not_become_choices() {
    let confirm = |percent| Event::Desktop {
        percent,
        source: "set property".into(),
    };
    // Both confirmations arrive late, together and in order.
    let mut laptop = Laptop::new(30.0);
    laptop.world.borrow_mut().hold_notifications = true;
    laptop.run(5.0);
    laptop.hold(5.0, 5.0);
    assert_eq!(laptop.writes(), [1, 2]);
    let held: Vec<_> = laptop.world.borrow_mut().held.drain(..).collect();
    laptop.world.borrow_mut().hold_notifications = false;
    laptop.world.borrow_mut().events.extend(held);
    laptop.run(2.0);
    assert_eq!(laptop.mode(), Mode::Automatic);
    // Repeats of the older and of the current one, much later.
    laptop.run(40.0);
    laptop.event(confirm(50));
    laptop.run(3.0);
    laptop.event(confirm(100));
    laptop.event(confirm(100));
    laptop.run(3.0);
    assert_eq!((laptop.level(), laptop.mode()), (2, Mode::Automatic));
    assert_eq!(laptop.writes(), [1, 2]);
}

#[test]
fn repeats_of_several_old_values_do_not_become_choices() {
    let repeat = |percent| Event::Desktop {
        percent,
        source: "set property".into(),
    };
    for order in [[50, 100], [100, 50], [50, 50]] {
        for spacing in [0.0, 0.3] {
            let mut laptop = Laptop::new(30.0);
            laptop.run(20.0);
            laptop.hold(5.0, 20.0);
            laptop.hold(100.0, 4.0);
            for percent in order {
                laptop.event(repeat(percent));
                laptop.run(spacing);
            }
            laptop.run(1.2);
            laptop.assert_everywhere(0);
            assert_eq!(laptop.mode(), Mode::Automatic, "{order:?}");
            assert_eq!(laptop.writes(), [1, 2, 0]);
        }
    }
}

/// UPower's confirmations are late, while GNOME repeats an old one.
#[test]
fn late_upower_confirmations_do_not_support_a_repeat() {
    let mut laptop = Laptop::new(30.0);
    laptop.world.borrow_mut().hold_notifications = true;
    laptop.run(5.0);
    laptop.hold(5.0, 5.0);
    let held: Vec<_> = laptop.world.borrow_mut().held.drain(..).collect();
    laptop.world.borrow_mut().hold_notifications = false;
    let (upower, desktop): (Vec<_>, Vec<_>) = held
        .into_iter()
        .partition(|event| matches!(event, Event::Written(_)));
    assert_eq!((upower.len(), desktop.len()), (2, 2));
    laptop.world.borrow_mut().events.extend(desktop.clone());
    laptop.run(3.0);
    laptop.world.borrow_mut().events.extend(upower);
    laptop.world.borrow_mut().events.extend(desktop);
    laptop.run(3.0);
    assert_eq!((laptop.level(), laptop.mode()), (2, Mode::Automatic));
}

/// Repeats must not hide a real choice made at the same time.
#[test]
fn choice_among_repeats_is_kept() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.hold(100.0, 6.0);
    laptop.hold(5.0, 4.0);
    for percent in [100, 0] {
        laptop.user(|world| {
            world.events.push_back(Event::Desktop {
                percent,
                source: "set property".into(),
            })
        });
    }
    laptop.user(|world| {
        world.quick_settings(100);
        world.quick_settings(0);
    });
    laptop.run(30.0);
    laptop.assert_everywhere(0);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
}

// --- lock screen --------------------------------------------------------------------

#[test]
fn nothing_is_written_while_locked() {
    // Locked but visible; blank but not locked; both, and GNOME dims.
    for (lock, blank) in [(true, false), (false, true), (true, true)] {
        let mut laptop = Laptop::new(100.0);
        laptop.run(6.0);
        laptop.user(|world| {
            if lock {
                world.lock(true);
            }
            if blank {
                world.gnome_idle(true);
            }
        });
        laptop.hold(5.0, 120.0);
        assert_eq!((laptop.level(), laptop.mode()), (0, Mode::Locked));
        assert_eq!(
            laptop.world.borrow().claims,
            0,
            "sensor in use while locked"
        );
        if lock && blank {
            // The lock screen wakes up first.
            laptop.user(|world| world.gnome_idle(false));
            laptop.run(30.0);
            assert_eq!((laptop.level(), laptop.mode()), (0, Mode::Locked));
        }
        laptop.user(|world| {
            if lock {
                world.lock(false);
            } else {
                world.gnome_idle(false);
            }
        });
        laptop.run(4.8);
        assert!(
            laptop.writes().is_empty(),
            "no full countdown after unlocking"
        );
        laptop.run(0.4);
        laptop.assert_everywhere(2);
        assert_eq!(laptop.mode(), Mode::Automatic);
    }
}

#[test]
fn lock_cancels_a_countdown_even_if_its_signal_is_missing() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(4.0);
    laptop.user(|world| world.session.locked = true);
    laptop.run(60.0);
    assert!(laptop.world.borrow().attempts.is_empty());
    assert_eq!(laptop.mode(), Mode::Locked);
}

#[test]
fn choice_made_on_the_lock_screen_is_kept() {
    let mut laptop = Laptop::new(100.0);
    laptop.run(6.0);
    laptop.user(|world| world.lock(true));
    laptop.run(5.0);
    laptop.user(|world| world.firmware_key(2));
    laptop.run(5.0);
    laptop.user(|world| world.lock(false));
    laptop.run(30.0);
    assert_eq!((laptop.level(), laptop.mode()), (2, Mode::ManualOverride));
}

#[test]
fn earlier_choice_survives_a_lock() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.user(|world| world.quick_settings(0));
    laptop.run(5.0);
    laptop.user(|world| world.gnome_idle(true));
    laptop.run(60.0);
    laptop.user(|world| world.gnome_idle(false));
    laptop.run(30.0);
    assert_eq!((laptop.level(), laptop.mode()), (0, Mode::ManualOverride));
}

#[test]
fn dimming_before_the_lock_is_recognised() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.user(|world| world.gnome_dim(true));
    laptop.run(20.0);
    assert_eq!((laptop.level(), laptop.mode()), (0, Mode::DesktopIdle));
    laptop.user(|world| world.gnome_dim(false));
    laptop.run(10.0);
    assert_eq!((laptop.level(), laptop.mode()), (2, Mode::Automatic));
}

// --- hotplug ------------------------------------------------------------------------

#[test]
fn second_keyboard_stops_automation_until_it_is_gone() {
    for announced in [true, false] {
        let mut laptop = Laptop::new(100.0);
        laptop.run(6.0);
        laptop.user(|world| world.plug("usb::kbd_backlight"));
        if announced {
            laptop.event(Event::Topology);
        }
        laptop.hold(10.0, 90.0);
        assert!(laptop.world.borrow().attempts.is_empty());
        let status = laptop.status();
        assert_eq!(status.mode, Mode::Blocked);
        assert!(
            status.errors[0].contains("usb::kbd_backlight"),
            "{status:?}"
        );

        laptop.user(|world| world.unplug("usb::kbd_backlight"));
        if announced {
            laptop.event(Event::Topology);
            laptop.run(5.2);
        } else {
            laptop.run(66.0);
        }
        laptop.assert_everywhere(2);
        assert_eq!(laptop.mode(), Mode::Automatic);
    }
}

#[test]
fn second_keyboard_during_a_countdown_prevents_the_write() {
    // The countdown ends at 12 s, between the regular checks at 10 and 15 s.
    let mut laptop = Laptop::new(100.0);
    laptop.run(7.0);
    laptop.hold(10.0, 4.5);
    laptop.user(|world| world.plug("usb::kbd_backlight"));
    laptop.run(30.0);
    assert!(laptop.world.borrow().attempts.is_empty());
}

#[test]
fn keyboard_can_disappear_and_return() {
    let mut laptop = Laptop::new(100.0);
    laptop.world.borrow_mut().proxy_override = Some(100.0);
    laptop.run(6.0);
    let led = laptop.world.borrow().led();
    let away = led.with_file_name("away");
    fs::rename(&led, &away).unwrap();
    laptop.world.borrow_mut().proxy_override = Some(5.0);
    laptop
        .controller
        .handle(Event::Topology, laptop.world.borrow().now);
    let now = laptop.world.borrow().now;
    let status = laptop.controller.status(now);
    assert_eq!((status.mode, status.level), (Mode::Blocked, None));
    assert!(status.errors[0].contains("no keyboard backlight"));
    fs::rename(&away, &led).unwrap();
    laptop.event(Event::Topology);
    laptop.run(4.7);
    assert!(laptop.writes().is_empty(), "no full countdown");
    laptop.run(0.6);
    assert_eq!(laptop.writes(), [2]);
}

#[test]
fn configured_keyboard_keeps_working_beside_a_new_one() {
    let config = Config {
        keyboard: Some(LED.into()),
        ..Config::default()
    };
    let mut laptop = Laptop::with(100.0, 2, 0, config);
    laptop.run(6.0);
    assert!(laptop.status().desktop_sync);
    laptop.user(|world| world.plug("usb::kbd_backlight"));
    laptop.hold(5.0, 6.0);
    assert_eq!(laptop.level(), 2);
    // GNOME may control either keyboard now, so it was not involved.
    assert_eq!(laptop.world.borrow().gnome.as_ref().unwrap().cache, 0);
    assert!(!laptop.status().desktop_sync);
}

#[test]
fn choice_for_one_keyboard_does_not_apply_to_another() {
    let mut laptop = Laptop::new(30.0);
    laptop.world.borrow_mut().proxy_override = Some(30.0);
    laptop.run(6.0);
    laptop.user(|world| world.quick_settings(0));
    laptop.run(3.0);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
    let led = laptop.world.borrow().led();
    fs::rename(&led, led.with_file_name("other::kbd_backlight")).unwrap();
    let now = laptop.world.borrow().now;
    laptop.controller.handle(Event::Topology, now);
    laptop.controller.tick(now);
    let status = laptop.controller.status(now);
    assert_eq!(status.keyboard.as_deref(), Some("other::kbd_backlight"));
    assert_eq!(status.mode, Mode::Automatic);
}

/// A new registration of the LED: is it the same keyboard?
#[test]
fn replaced_keyboard_starts_afresh_but_a_reconnected_one_does_not() {
    let serial = |serial| {
        [
            ("idVendor", "05ac"),
            ("idProduct", "024f"),
            ("serial", serial),
        ]
    };
    let (a, b) = (serial("A"), serial("B"));
    let built_in: &[(&str, &str)] = &[];
    let nameless = &a[..2];
    for (before, after, same) in [
        (Some(&a[..]), Some(&a[..]), true),
        (Some(built_in), Some(built_in), true),
        (Some(&a[..]), Some(&b[..]), false),
        (Some(nameless), Some(nameless), false),
        (None, None, false),
    ] {
        let mut laptop = Laptop::new(30.0);
        laptop.user(|world| world.describe(before));
        laptop.run(6.0);
        laptop.user(|world| world.quick_settings(0));
        laptop.run(3.0);
        laptop.user(|world| world.reregister(after));
        laptop.run(12.0);
        let expected = if same {
            (0, Mode::ManualOverride)
        } else {
            (1, Mode::Automatic)
        };
        assert_eq!((laptop.level(), laptop.mode()), expected, "{after:?}");
    }
}

#[test]
fn keyboard_replaced_during_suspend_starts_afresh() {
    for replaced in [true, false] {
        let mut laptop = Laptop::new(30.0);
        laptop.run(6.0);
        laptop.user(|world| world.quick_settings(0));
        laptop.run(3.0);
        laptop.event(Event::Sleep(true));
        if replaced {
            laptop.user(|world| world.reregister(None));
        }
        laptop.event(Event::Sleep(false));
        laptop.run(12.0);
        assert_eq!(laptop.level(), u32::from(replaced));
    }
}

#[test]
fn glow_is_learned_again_for_a_replaced_keyboard() {
    let mut laptop = Laptop::new(10.0);
    laptop.user(|world| world.glow = |level| 27.5 * level as f64);
    laptop.run(60.0);
    assert_eq!(laptop.writes(), [2, 0, 2]);
    laptop.user(|world| {
        world.reregister(None);
        world.glow = |_| 0.0;
    });
    laptop.hold(70.0, 8.0);
    assert_eq!(
        laptop.level(),
        0,
        "compensated glow the new one does not have"
    );
}

#[test]
fn second_iio_sensor_stops_automation() {
    let mut iio = Iio::new().file("iio:device0/in_illuminance_input", "100");
    iio.0.run(6.0);
    let mut iio = iio
        .file("iio:device0/in_illuminance_input", "5")
        .file("iio:device1/in_illuminance_input", "100");
    iio.0.run(30.0);
    assert!(iio.0.world.borrow().attempts.is_empty());
    assert!(iio.0.status().errors[0].contains("set iio_device"));
}
