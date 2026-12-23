//! The acceptance checks of README.md on simulated hardware and time.
//! A1 and the uninstall part of A8 are covered by tests/package/run.sh.

mod common;

use autokeylight::{config::Config, controller::Event, fault::FaultKind, status::Mode};
use common::{LED, Laptop, fault};
use std::{fs, time::Duration};

fn iio(laptop: &Laptop, files: &[(&str, &str)]) {
    let world = laptop.world.borrow();
    let device = world.sysfs.path().join("bus/iio/devices/iio:device0");
    fs::create_dir_all(&device).unwrap();
    for (name, value) in files {
        fs::write(device.join(name), value).unwrap();
    }
}

#[test]
fn a2_raw_and_proxy_readings_agree() {
    let mut proxy = Laptop::new(30.2);
    let mut raw = Laptop::new(0.0);
    raw.world.borrow_mut().proxy = Some(fault(FaultKind::Unavailable, "no proxy"));
    iio(
        &raw,
        &[
            ("in_illuminance_raw", "302\n"),
            ("in_illuminance_offset", "0\n"),
            ("in_illuminance_scale", "0.100000000\n"),
        ],
    );
    for (laptop, source) in [(&mut proxy, "iio-sensor-proxy"), (&mut raw, "IIO sysfs")] {
        laptop.run(4.8);
        assert_eq!(laptop.level(), 0, "{source}: too early");
        laptop.run(0.3);
        assert_eq!(laptop.level(), 1, "{source}");
        let status = laptop.status();
        assert!((status.lux.unwrap() - 30.2).abs() < 1e-9);
        assert!(status.sensor.unwrap().starts_with(source));
        assert_eq!(laptop.writes(), [1]);
    }
}

#[test]
fn a3_sequence_with_hysteresis() {
    let mut laptop = Laptop::new(0.0);
    for (lux, level) in [(0.0, 2), (15.0, 2), (20.0, 1), (40.0, 1), (60.0, 0)] {
        laptop.hold(lux, 5.0);
        assert_eq!(laptop.level(), level, "at {lux} lux");
    }
    assert_eq!(laptop.writes(), [2, 1, 0]);
}

#[test]
fn a3_fresh_start_at_15_lux_is_half() {
    let mut laptop = Laptop::new(15.0);
    laptop.run(5.0);
    assert_eq!(laptop.level(), 1);
}

#[test]
fn a3_hysteresis_applies_when_levels_coincide() {
    // On a binary keyboard maximum and half are both level 1, but the state
    // still has to be tracked.
    let mut laptop = Laptop::with(0.0, 1, 0, Config::default());
    laptop.run(5.0);
    laptop.hold(17.0, 10.0);
    assert_eq!(laptop.status().automatic_target.as_deref(), Some("maximum"));
    laptop.hold(20.0, 6.0);
    assert_eq!(laptop.status().automatic_target.as_deref(), Some("half"));
    laptop.hold(17.0, 6.0);
    assert_eq!(laptop.status().automatic_target.as_deref(), Some("half"));
    assert_eq!(laptop.writes(), [1]);
}

#[test]
fn a4_alternating_light_does_not_flicker() {
    let mut laptop = Laptop::new(39.0);
    for _ in 0..15 {
        laptop.hold(39.0, 2.0);
        laptop.hold(41.0, 2.0);
    }
    assert!(laptop.writes().is_empty());
    laptop.hold(39.0, 4.8);
    assert!(laptop.writes().is_empty());
    laptop.run(0.3);
    assert_eq!(laptop.writes(), [1]);
}

#[test]
fn a5_half_brightness_for_different_ranges() {
    for (max, half) in [(1, 1), (2, 1), (3, 2), (4, 2), (100, 50), (255, 128)] {
        for gnome in [true, false] {
            let mut laptop = Laptop::with(30.0, max, 0, Config::default());
            if !gnome {
                laptop = laptop.without_gnome();
            }
            laptop.run(6.0);
            assert_eq!(laptop.level(), half, "max {max}, gnome {gnome}");
            laptop.run(60.0);
            assert_eq!(laptop.level(), half, "max {max} changed again");
            assert_eq!(laptop.mode(), Mode::Automatic);
        }
    }
}

#[test]
fn a6_manual_off_lasts_until_the_light_changes() {
    for gnome in [true, false] {
        let mut laptop = Laptop::new(30.0);
        if !gnome {
            laptop = laptop.without_gnome();
        }
        laptop.run(6.0);
        laptop.user(|world| world.firmware_key(0));
        laptop.run(60.0);
        assert_eq!(laptop.level(), 0);
        assert_eq!(laptop.mode(), Mode::ManualOverride);
        laptop.hold(10.0, 4.8);
        assert_eq!(laptop.level(), 0);
        laptop.run(0.3);
        assert_eq!(laptop.level(), 2);
        assert_eq!(laptop.mode(), Mode::Automatic);
    }
}

#[test]
fn a7_lost_sensor_cancels_a_pending_change() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(3.0);
    laptop.world.borrow_mut().proxy = Some(fault(FaultKind::Missing, "sensor unplugged"));
    laptop.event(Event::SensorService);
    laptop.run(30.0);
    assert!(laptop.writes().is_empty());
    let status = laptop.status();
    assert_eq!(status.mode, Mode::Blocked);
    assert_eq!(status.lux, None);
    assert!(status.errors[0].contains("sensor unplugged"));

    // Back again: the countdown starts over with a fresh reading.
    laptop.world.borrow_mut().proxy = None;
    laptop.world.borrow_mut().room = 30.0;
    laptop.event(Event::SensorService);
    laptop.run(4.7);
    assert!(laptop.writes().is_empty());
    laptop.run(0.5);
    assert_eq!(laptop.writes(), [1]);
    assert_eq!(laptop.mode(), Mode::Automatic);
}

#[test]
fn a7_denied_write_is_reported_and_retried_slowly() {
    for gnome in [true, false] {
        let mut laptop = Laptop::new(5.0);
        if !gnome {
            laptop = laptop.without_gnome();
        }
        laptop.world.borrow_mut().deny = Some(fault(FaultKind::Permission, "write denied"));
        laptop.run(120.0);
        assert_eq!(laptop.level(), 0);
        let status = laptop.status();
        assert_eq!((status.mode, status.level), (Mode::Blocked, Some(0)));
        assert!(status.errors[0].contains("write denied"));
        assert_eq!(status.automatic_target, None);
        let attempts = laptop.world.borrow().attempts.len();
        assert!((3..=8).contains(&attempts), "{attempts} attempts");

        laptop.world.borrow_mut().deny = None;
        laptop.run(61.0);
        assert_eq!(laptop.level(), 2);
        assert!(laptop.status().errors.is_empty());
    }
}

#[test]
fn a7_write_without_effect_is_not_success() {
    for gnome in [true, false] {
        let mut laptop = Laptop::new(5.0);
        if !gnome {
            laptop = laptop.without_gnome();
        }
        laptop.world.borrow_mut().ignore_writes = true;
        laptop.run(10.0);
        let status = laptop.status();
        assert_eq!((status.mode, status.level), (Mode::Blocked, Some(0)));
        assert!(status.errors[0].contains("stayed at 0"), "{status:?}");
    }
}

#[test]
fn a7_indistinguishable_keyboards_are_left_alone() {
    let mut laptop = Laptop::new(5.0);
    let other = laptop
        .world
        .borrow()
        .led()
        .with_file_name("usb::kbd_backlight");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("max_brightness"), "3").unwrap();
    fs::write(other.join("brightness"), "1").unwrap();
    laptop.run(120.0);
    assert_eq!(laptop.world.borrow().attempts.len(), 0);
    let status = laptop.status();
    assert_eq!(status.mode, Mode::Blocked);
    assert!(status.errors[0].contains(LED) && status.errors[0].contains("usb::kbd_backlight"));

    fs::remove_dir_all(&other).unwrap();
    laptop.run(66.0);
    assert_eq!(laptop.level(), 2);
}

#[test]
fn a8_suspend_resume_and_pause() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(3.0);
    laptop.event(Event::Sleep(true));
    laptop.run(20.0);
    assert!(laptop.writes().is_empty(), "wrote while suspending");
    assert_eq!(laptop.world.borrow().claims, 0, "sensor still in use");
    assert_eq!(laptop.mode(), Mode::Suspended);

    laptop.world.borrow_mut().room = 30.0;
    laptop.event(Event::Sleep(false));
    laptop.run(4.7);
    assert!(laptop.writes().is_empty(), "old countdown survived");
    laptop.run(0.5);
    assert_eq!(laptop.writes(), [1]);

    laptop.pause();
    laptop.hold(5.0, 60.0);
    laptop.hold(100.0, 60.0);
    assert_eq!(laptop.writes(), [1], "wrote while paused");
    assert_eq!(laptop.mode(), Mode::Paused);

    laptop.resume();
    laptop.run(4.8);
    assert_eq!(laptop.writes(), [1]);
    laptop.run(0.4);
    assert_eq!(laptop.writes(), [1, 0]);
}

#[test]
fn a8_firmware_reset_during_suspend_is_repaired() {
    let mut laptop = Laptop::new(5.0);
    laptop.run(6.0);
    laptop.event(Event::Sleep(true));
    laptop.user(|world| world.set_hardware(0)); // GNOME's cache is now stale.
    laptop.event(Event::Sleep(false));
    laptop.run(6.0);
    laptop.assert_everywhere(2);
    assert_eq!(laptop.mode(), Mode::Automatic);
}

#[test]
fn a9_keyboard_glow_does_not_cause_a_loop() {
    let mut laptop = Laptop::new(10.0);
    laptop.world.borrow_mut().glow = |level| if level > 0 { 55.0 } else { 0.0 };
    laptop.run(60.0);
    assert_eq!(laptop.writes(), [2, 0, 2], "one cycle to learn the glow");
    laptop.run(3600.0);
    assert_eq!(laptop.writes(), [2, 0, 2], "kept toggling");
    laptop.hold(100.0, 6.0);
    assert_eq!(laptop.level(), 0, "bright room ignored");
    laptop.run(600.0);
    assert_eq!(laptop.writes(), [2, 0, 2, 0]);
}

#[test]
fn a10_quick_settings_follows_automation() {
    let mut laptop = Laptop::new(10.0);
    for (lux, level) in [(10.0, 2), (30.0, 1), (70.0, 0)] {
        laptop.hold(lux, 6.0);
        laptop.assert_everywhere(level);
        assert_eq!(laptop.mode(), Mode::Automatic);
        assert!(laptop.status().desktop_sync);
    }
    laptop.run(60.0);
    assert_eq!(laptop.mode(), Mode::Automatic);
    assert_eq!(laptop.writes(), [2, 1, 0]);
}

#[test]
fn a11_turning_off_in_quick_settings_is_a_manual_choice() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.assert_everywhere(1);
    laptop.user(|world| world.quick_settings(0));
    laptop.run(10.0);
    laptop.assert_everywhere(0);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
    laptop.hold(10.0, 5.1);
    laptop.assert_everywhere(2);
    assert_eq!(laptop.mode(), Mode::Automatic);
}

#[test]
fn a12_paused_status_follows_quick_settings() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    laptop.pause();
    for (percent, level) in [(0, 0), (100, 2), (50, 1)] {
        laptop.user(|world| world.quick_settings(percent));
        laptop.assert_everywhere(level);
        laptop.run(30.0);
        laptop.assert_everywhere(level);
        assert_eq!(laptop.mode(), Mode::Paused);
    }
    assert_eq!(laptop.writes(), [1]);
}

#[test]
fn a13_repeated_and_late_confirmations_are_harmless() {
    let mut laptop = Laptop::new(30.0);
    laptop.run(6.0);
    let confirmation = Event::Desktop {
        percent: 50,
        source: "set property".into(),
    };
    for _ in 0..5 {
        laptop.event(confirmation.clone());
        laptop.event(Event::Keyboard);
        laptop.run(0.5);
    }
    laptop.run(10.0);
    assert_eq!(laptop.mode(), Mode::Automatic);
    assert_eq!(laptop.writes(), [1]);

    // The user switches off; a confirmation of level 1 is seen before the
    // notification about the user's change, and again after it.
    laptop.world.borrow_mut().hold_notifications = true;
    laptop.user(|world| world.quick_settings(0));
    laptop.event(confirmation.clone());
    assert_eq!(laptop.status().level, Some(0));
    laptop.run(0.3);
    let held: Vec<_> = {
        let mut world = laptop.world.borrow_mut();
        world.hold_notifications = false;
        world.held.drain(..).collect()
    };
    for event in held {
        laptop.event(event);
    }
    laptop.event(confirmation);
    laptop.run(30.0);
    laptop.assert_everywhere(0);
    assert_eq!(laptop.mode(), Mode::ManualOverride);
    assert_eq!(laptop.writes(), [1]);
}

#[test]
fn startup_never_changes_the_level_early() {
    let mut laptop = Laptop::with(100.0, 2, 2, Config::default());
    laptop.run(4.8);
    assert_eq!(laptop.level(), 2);
    laptop.run(0.3);
    assert_eq!(laptop.level(), 0);
    let mut held = Laptop::with(50.0, 2, 1, Config::default());
    held.run(600.0);
    assert_eq!((held.level(), held.writes()), (1, vec![]));
}

#[test]
fn stability_time_is_configurable() {
    let config = Config {
        stability_seconds: 2.0,
        ..Config::default()
    };
    let mut laptop = Laptop::with(5.0, 2, 0, config);
    laptop.run(2.1);
    assert_eq!(laptop.level(), 2);
    assert!(laptop.world.borrow().writes[0].0 >= Duration::from_secs(1002));
}
