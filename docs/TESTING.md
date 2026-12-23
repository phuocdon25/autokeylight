# Testing

## What has been verified, and how

| Kind | Scope | State |
| --- | --- | --- |
| Simulation | Decision logic, sysfs handling and synchronization with a model of GNOME, on temporary files and a simulated clock (`tests/acceptance.rs`, `tests/regressions.rs`) | Automated |
| Real binary, mock services | The program on private D-Bus daemons, in real time (`tests/dbus.rs`) | Automated |
| Real package, mock hardware | Installation, two logins, upgrade and removal with real systemd in a container (`tests/package/run.sh`) | Automated |
| Source inspection | Behavior of gnome-settings-daemon 50.0, GNOME Shell 50.1, UPower 1.91.1, iio-sensor-proxy 3.8 | Done once; the GNOME model in `tests/common/mod.rs` is based on it |
| Read-only look at one laptop | Interfaces, permissions and values listed in [HARDWARE.md](HARDWARE.md) | Done once |
| Physical smoke test | Everything below | **Not done** |

The simulated GNOME is only as good as the reading of its source. A10–A12 stay
open until the physical test has passed.

## Run the tests

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features                      # needs dbus-daemon
dpkg-buildpackage --no-sign --build=binary
tests/package/run.sh ../autokeylight_*.deb     # needs Docker
```

None of them touches the host's buses, services or backlight. CI runs all.

## Traceability

A = `tests/acceptance.rs`, R = `tests/regressions.rs`, D = `tests/dbus.rs`,
P = `tests/package/run.sh`, U = unit tests in `src`.

### Acceptance checks

| ID | Tests | Still needs hardware |
| --- | --- | --- |
| A1 | P: enabled for all users, two logins with one process each, both devices found | Yes: real desktop login |
| A2 | A `a2_raw_and_proxy_readings_agree` | |
| A3 | A `a3_*` (3 tests) | |
| A4 | A `a4_alternating_light_does_not_flicker` | |
| A5 | A `a5_half_brightness_for_different_ranges` | |
| A6 | A `a6_manual_off_lasts_until_the_light_changes` | |
| A7 | A `a7_*` (4 tests); D `without_gnome_upower_is_used_and_denial_is_reported` | |
| A8 | A `a8_*` (2 tests); D `pause_survives_a_restart_and_suspend_stops_writes`; P: removal while running | Yes: real suspend |
| A9 | A `a9_keyboard_glow_does_not_cause_a_loop`; R `glow_of_*` (6 tests) | Yes: real glow |
| A10 | A `a10_quick_settings_follows_automation`; D `gnome_session` | Yes: real menu |
| A11 | A `a11_turning_off_in_quick_settings_is_a_manual_choice`; D `gnome_session` | Yes: real menu |
| A12 | A `a12_paused_status_follows_quick_settings` | Yes: real menu |
| A13 | A `a13_repeated_and_late_confirmations_are_harmless`; R `own_confirmation_arriving_after_dimming_is_not_a_choice` | |

### Requirements

| Requirement | Tests |
| --- | --- |
| R1 package, dependencies, start at login | P |
| R1 one controller | D `gnome_session` (second instance exits); P |
| R1 desktop user, no root, udev rules or groups | P |
| R1 no writes while suspended or inactive, fresh readings afterwards | A `a8_*`; R `inactive_session_is_left_alone`, `session_is_checked_again_right_before_writing`; U `session` |
| R1 clean stop and removal | P |
| R2 keyboard discovery; no RGB or other LEDs | R `unusable_keyboards_are_refused`, `configured_keyboard_resolves_ambiguity_without_using_gnome`; A `a7_indistinguishable_keyboards_are_left_alone` |
| R2 proxy preferred, IIO fallback, units, scaling | A `a2_*`; R `raw_values_use_offset_before_scale`, `processed_values_are_not_scaled_again`, `indexed_channels_can_share_the_scale`; D `vendor_units_fall_back_to_iio` |
| R2 invalid, stale, uncalibrated or ambiguous data | R `unusable_sensors_are_refused`, `several_sensors_are_ambiguous_unless_configured`, `zero_lux_is_valid_and_bad_proxy_values_are_not`, `a_sensor_that_dies_silently_is_noticed` |
| R2 bounded retries | A `a7_denied_write_is_reported_and_retried_slowly` |
| R3 table, rounding, hysteresis, stability | A `a3_*`, `a4_*`, `a5_*`; R `noise_around_every_threshold_is_quiet`, `hold_band_cancels_a_pending_change` |
| R3 no change at startup | A `startup_never_changes_the_level_early` |
| R3 steady sensor | R `steady_sensor_without_events_still_works` |
| R3 verified writes | A `a7_write_without_effect_is_not_success` |
| R3 glow; real light not suppressed | A `a9_*`; R `glow_of_*`, `lamp_switched_on_right_after_the_keyboard_still_counts`; U `glow` |
| R4 manual override | A `a6_*`; R `hold_band_does_not_end_a_manual_choice`, `choice_during_a_countdown_cancels_it`, `choice_before_the_first_reading_is_kept`, `manual_choice_survives_suspend`, `other_programs_count_as_the_user` |
| R4 status, pause, resume | D all; A `a8_*`, `a12_*`; R `changes_while_paused_do_not_linger_as_a_choice` |
| R4 local only | Unit option `RestrictAddressFamilies=AF_UNIX`; by inspection: no camera, input or network code |
| R5 menu follows automation | A `a10_*`, `a8_firmware_reset_during_suspend_is_repaired` |
| R5 menu changes are manual | A `a11_*`, `a12_*`; R `choice_made_during_a_write_wins`, `returning_to_the_previous_level_during_a_write_is_also_a_choice` |
| R5 confirmations | A `a13_*` |
| R5 no unintended override from idle dimming | R `idle_dimming_is_not_a_manual_choice`, `locking_the_screen_right_after_input_is_dimming_too`, `stale_*_restored_after_idle_is_corrected`, `manual_choice_survives_idle_dimming` |

## Physical smoke test

This installs the package and changes the keyboard brightness. Use a laptop
where that is acceptable, with Ubuntu 26.04 and GNOME. Disable similar tools
first. A lamp with a dimmer, or a cloth over the sensor, sets the light.

Keep an independent reading open in a second terminal:

```sh
watch -n 0.5 'cat /sys/class/leds/*kbd_backlight*/brightness; autokeylight status'
```

At each step compare the keyboard itself, this reading, the status, and
**Keyboard** in Quick Settings. Levels below are for a 0–2 keyboard.

| # | Do | Expect | Covers |
| --- | --- | --- | --- |
| 1 | Install, log out, log in, twice | `systemctl --user is-active autokeylight` says active; status names sensor and keyboard; no error | A1 |
| 2 | Open Quick Settings and leave it open. Hold about 10, 30, then 70 lux for 10 s each | Level 2, 1, 0; menu on, on, off with the matching level, without reopening it; mode stays automatic | A10 |
| 3 | At 30 lux and level 1, switch **Keyboard** off. Wait 10 s. Then 10 lux | Everything stays off, mode "manual override"; about 5 s after the change to 10 lux everything shows 2 | A11, A6 |
| 4 | `autokeylight pause`, then use each level in Quick Settings, and change the light | Status follows the menu; mode stays paused; nothing else changes the level | A12 |
| 5 | `autokeylight resume` | Automatic level after 5 s | A8 |
| 6 | Repeat step 3 with the brightness key instead of the menu | Same result | R4 |
| 7 | Suspend in the dark, wake up in bright light, and the reverse | No change for 5 s after waking, then the right level | A8 |
| 8 | Dark room, automatic, 10 minutes | At most one off/on cycle, then steady. Then switch on a bright light: off | A9 |
| 9 | Dark room: lock with Super+L, wait a minute, unlock | Off while locked, back on afterwards, mode automatic | R5 |
| 10 | Switch to another user, change the light, return | No change while away | R1 |
| 11 | `sudo apt purge autokeylight` | `pgrep autokeylight` prints nothing; the level stays; brightness key and menu still work | A8 |

Record laptop model, kernel, `gnome-shell --version`, results and the output of
`autokeylight status --json` for [HARDWARE.md](HARDWARE.md).
