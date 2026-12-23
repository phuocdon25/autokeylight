# AutoKeyLight

**Status** — First implementation (0.1.0). It is tested on simulated hardware only. Automatic control on a physical laptop has not been verified yet, see [docs/TESTING.md](docs/TESTING.md).

```sh
sudo apt install ./autokeylight_0.1.0_amd64.deb   # starts at the next login
autokeylight status                               # also: pause, resume
```

[Installation](docs/INSTALL.md) · [Architecture](docs/ARCHITECTURE.md) · [Hardware](docs/HARDWARE.md) · [Troubleshooting](docs/TROUBLESHOOTING.md) · [Testing](docs/TESTING.md) · [License (MIT)](LICENSE)

The rest of this document defines the requirements.

AutoKeyLight should turn a laptop keyboard backlight on in dim surroundings and off in bright surroundings. On supported Ubuntu laptops, a user should be able to install one package and get useful behavior without identifying hardware, editing configuration, or running setup commands.

## First release

Target Ubuntu 26.04 LTS with GNOME, systemd and an active local desktop session. Start with a laptop that exposes one ambient light sensor and one adjustable keyboard backlight. The reference device is a Lenovo ThinkBook 16 G6+ AHP with an IIO light sensor, a keyboard LED named `platform::kbd_backlight` and hardware levels 0, 1 and 2. These are example capabilities, not identifiers to hardcode. Hardware control and end-to-end behavior still need validation.

The following defaults are proposed for the first release. Keep them documented and independently testable.

### R1 — Installation and lifecycle

- Deliver a Debian package with declared dependencies. Start automatically at the next graphical login, with a documented way to start immediately. Only one controller may manage a keyboard at a time.
- Run as the desktop user. Do not require a persistent root process, broadly writable device files or manual group changes. Leave unrelated desktop power settings untouched.
- Pause writes during suspend and inactive sessions. On resume or session activation, rediscover devices and wait for fresh valid readings before acting. Stop and uninstall cleanly without changing unrelated services.

### R2 — Hardware detection

- Discover keyboard LEDs by capability and name, including devices containing `kbd_backlight` under `/sys/class/leds`. Read current and maximum brightness. Never change display brightness, indicator LEDs or RGB lighting.
- Prefer lux readings from iio-sensor-proxy over D-Bus. If unavailable, support a compatible IIO illuminance channel with known units. For raw readings use `lux = (raw + offset) × scale`. Do not scale an already processed lux value twice.
- Reject invalid, stale or uncalibrated data. Zero lux is valid. Missing hardware, ambiguous devices, unsupported units or permission errors must leave brightness unchanged and produce an actionable status. Retry transient failures with bounded frequency.

### R3 — Automatic brightness

Use the first valid light measurement to start a stability timer. Preserve the current brightness until the target has remained stable for 5 seconds. Never turn off the keyboard unconditionally at startup.

| Ambient light | Initial target |
| --- | --- |
| Below 15 lux | Maximum |
| 15 to below 40 lux | Half brightness |
| 40 to below 60 lux | Keep current level |
| 60 lux or above | Off |

- Round half brightness up to the nearest supported integer, with a minimum of 1 on a working keyboard. Clamp all writes to the device range. A binary keyboard uses 1 for both lit states.
- After entering maximum brightness below 15 lux, keep that target until at least 20 lux. Apply this rule to the automatic state even when hardware levels coincide. The 40–60 lux band preserves the last applied level and cancels pending changes.
- Cancel pending changes if the target changes or data becomes invalid. A steady sensor need not emit repeated change events. Avoid redundant writes. Verify the resulting hardware level and handle rejected writes without reporting false success.
- Prevent repeated on/off cycles caused by light from the keyboard reaching the sensor. Test with a simulated feedback loop. Do not permanently suppress a genuine increase in room light.

### R4 — Manual control and diagnostics

- Respect changes from keyboard shortcuts and desktop controls. Distinguish external changes from acknowledgements of the tool's own writes. Cancel pending writes on manual adjustment and preserve the chosen level until a different automatic target is stable for 5 seconds or the user explicitly resumes automation. Entering the hold band alone does not end the override.
- Provide documented commands to show status, pause and resume. Pause leaves the current level untouched. Status must identify the sensor source, lux if valid, keyboard, actual and maximum levels, current mode and any blocking error.
- Operate locally without network access, camera access, keystroke capture or telemetry. Prefer sensor events and use bounded polling only where needed.

### R5 — Two-way sync with GNOME Quick Settings

- Keep the built-in **Keyboard** control in GNOME Quick Settings usable. After an automatic change, its on/off state and any displayed brightness level must match the actual keyboard backlight without reopening the menu. Level 0 is off. Every positive level is on.
- When the user toggles **Keyboard** or selects a brightness level, update AutoKeyLight status from the resulting hardware level and apply the R4 manual override. While automation is paused, keep reporting the actual level without resuming or writing to the device.
- Treat notifications confirming an automatic change as acknowledgements, even if repeated. They must neither trigger a manual override nor cause another write. A delayed acknowledgement must never undo a newer manual choice.

## Acceptance checks

Use simulated devices and a controllable clock for automated tests. Check actual resulting levels and absence of unintended writes. Document a separate physical smoke test and distinguish measured results from simulations.

| ID | Scenario | Expected result |
| --- | --- | --- |
| A1 | Install on a supported clean Ubuntu desktop and log in twice | One active user service, correct devices, no manual configuration |
| A2 | Raw 302, offset 0, scale 0.1 or proxy value 30.2 lux | Both paths produce 30.2 lux and level 1 on a 0–2 keyboard after 5 seconds |
| A3 | From off, hold 0, 15, 20, 40, 60 lux in sequence for 5 seconds each | Levels 2, 2, 1, 1, 0. A fresh start at exactly 15 lux selects 1 |
| A4 | From off, alternate 39 and 41 lux every 2 seconds, then hold 39 | No flicker. Turns on only after 5 uninterrupted seconds at 39 |
| A5 | At 30 lux test maxima 1, 2, 4 and 255 | Levels 1, 1, 2 and 128 respectively |
| A6 | At 30 lux manually turn off, then hold 10 lux | Remains off at 30 lux. Returns to maximum after 5 seconds at 10 lux |
| A7 | Lose sensor data during a pending change, deny a write, or encounter multiple indistinguishable keyboards | No guessed writes or false success. Status explains the problem. Recovery uses fresh data |
| A8 | Suspend, change lighting, resume, pause, resume automation and uninstall | No stale or paused writes. Fresh readings drive recovery. No controller remains after removal |
| A9 | Simulate a sensor reading 10 lux while off and 65 lux solely from keyboard glow while on, then raise room light to 100 lux | Controller settles without recurring toggles and ultimately switches off in the bright room |
| A10 | On a 0–2 keyboard, keep GNOME Quick Settings open. Hold 10, 30 and 70 lux in sequence for at least 5 seconds each | Hardware and status show 2, 1 and 0. Keyboard shows on, on and off with matching levels where displayed. Automation stays active |
| A11 | At 30 lux and level 1, turn Keyboard off in Quick Settings. Wait 10 seconds, then hold 10 lux for 5 seconds | Hardware, menu and status stay off at 30 lux. All return to maximum at 10 lux |
| A12 | Pause automation and change brightness in Quick Settings | Status follows the hardware. Automation stays paused and issues no writes |
| A13 | Simulate duplicate confirmations for an automatic change to level 1, then deliver a late confirmation after the user selects off | No override from duplicates or extra writes. The manual off choice and status survive the late confirmation |

Verify A10–A12 in a real GNOME session as part of the physical smoke test. Compare the visible control and AutoKeyLight status with an independent hardware brightness reading at each step.

## Implementation guidance

Rust with a systemd user service is preferred. Keep sensor input, brightness decisions and device writes independently testable. Evaluate session-authorized logind or UPower controls on real hardware. Avoid requiring display capture or a full desktop UI.

Defer adaptive preference learning, idle timers, GTK settings, a separate AutoKeyLight Quick Settings tile and distribution-specific packaging beyond Ubuntu. The initial release should work without training.

## Prior work

- [kb-autolight](https://github.com/bod09/kb-autolight/blob/4da48a3156ec75d1b4d91bd53a5586f804040d9a/kb-autolight.py#L235-L308) demonstrates delayed switching and compensation for keyboard glow. Its raw thresholds are device-specific.
- [wluma sensor handling](https://github.com/max-baz/wluma/blob/ba70dbbe6e42a70e8af5f6a0c05f15f5d2fd7e69/src/als/iio.rs#L50-L73) and [keyboard discovery](https://github.com/max-baz/wluma/blob/ba70dbbe6e42a70e8af5f6a0c05f15f5d2fd7e69/src/config/discovery.rs#L129-L154) illustrate backend selection and device discovery.

These links are design references. If code is reused, document its origin and preserve the applicable [MIT](https://github.com/bod09/kb-autolight/blob/4da48a3156ec75d1b4d91bd53a5586f804040d9a/LICENSE) or [ISC](https://github.com/max-baz/wluma/blob/ba70dbbe6e42a70e8af5f6a0c05f15f5d2fd7e69/LICENSE) notices.
