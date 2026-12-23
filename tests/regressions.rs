//! Edge cases beyond the acceptance checks.

mod common;

use autokeylight::{config::Config, controller::Event, fault::FaultKind, status::Mode};
use common::{LED, Laptop, fault};
use std::fs;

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
        world.idle = std::time::Duration::ZERO; // Super+L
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
        laptop.user(|world| world.idle = std::time::Duration::ZERO); // typing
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
    for room in (0..70).step_by(3) {
        let mut laptop = Laptop::new(room as f64);
        laptop.world.borrow_mut().glow = glow;
        laptop.run(120.0);
        let settled = laptop.writes();
        assert!(settled.len() <= 6, "room {room}: {settled:?}");
        laptop.run(600.0);
        assert_eq!(laptop.writes(), settled, "room {room}: kept toggling");
        laptop.hold(200.0, 30.0);
        assert_eq!(laptop.level(), 0, "room {room}: not off");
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
