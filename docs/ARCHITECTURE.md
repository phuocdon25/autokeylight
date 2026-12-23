# Architecture

AutoKeyLight is one unprivileged process per desktop session. It sleeps until a
D-Bus signal or a timer it set itself wakes it up.

```
 iio-sensor-proxy ─┐                                    ┌─► gnome-settings-daemon ─► UPower ─┐
 (or IIO sysfs)    ├─► controller ─► engine ─► keyboard ┼─► UPower ──────────────────────────┼─► LED
 logind, UPower,   │   (checks       (decides) (writes, └─► logind ──────────────────────────┘    │
 GNOME signals ────┘    again)                 verifies) ◄───────────── sysfs read ────────────────┘
```

| Module | Responsibility | Tested with |
| --- | --- | --- |
| `engine` | Thresholds, hysteresis, stability timer, manual override. No I/O; time is an argument. | simulated clock |
| `announcements` | Tells GNOME's confirmations from user changes. | unit tests |
| `glow` | Learns how much light the keyboard adds to the sensor. | simulated clock |
| `sensor` | Lux from iio-sensor-proxy or IIO sysfs; validation. | temporary sysfs, mock proxy |
| `keyboard` | LED discovery, reading, verified writing. | temporary sysfs, simulated GNOME |
| `session` | Is this the active, unlocked local user session? | unit tests |
| `controller` | Ties these together, attributes changes, retries, status. | all of the above |
| `bus` | The real D-Bus services behind the hardware traits. | real binary on private buses |
| `daemon`, `main` | Event loop, control interface, command line. | real binary on private buses |
| `config` | Optional TOML file. | unit tests |

## Decisions

### Writes go through GNOME first

This is what makes R5 work, and it is not obvious. In gnome-settings-daemon
50.0 (`plugins/power/gsd-power-manager.c`):

- The Keyboard control in Quick Settings shows the level *cached* by
  gnome-settings-daemon, not the hardware level.
- `upower_kbd_proxy_signal_cb` ignores UPower changes with source `external`,
  assuming it caused them itself. A program that writes through UPower or
  logind therefore leaves the menu wrong.
- `upower_kbd_set_brightness` does nothing if the cache already has the wanted
  value. With a wrong cache, the user's click can be lost.

AutoKeyLight therefore sets the property the menu itself uses,
`org.gnome.SettingsDaemon.Power.Keyboard.Brightness`. This updates the cache,
the menu and the hardware together. A direct write through UPower follows only
if the hardware did not reach the level although GNOME shows it. That happens
if the cache was stale, for example after a firmware reset, or if a whole
percentage cannot express the level (128 of 255).

After every change, GNOME's value is read back like the hardware level. If the
hardware already has the target level but the menu shows something else, only
the menu is corrected; GNOME offers no way to do that without writing the same
level once more. If both agree, nothing is written. Between an unannounced
change by another program and the next automatic change the menu may be wrong;
`status` then reports what it shows.

Without GNOME, UPower is used, then logind. UPower does not check whether the
caller's session is active, so AutoKeyLight checks this itself before each
write. If several keyboard backlights exist and one is configured, GNOME is not
used, because it may control the other one.

Rejected: udev rules or a setuid helper (R1 forbids broad permissions, and they
would bypass the menu), and a root daemon.

### Signals are hints

Every notification only causes the current value to be read again. A repeated or
late confirmation then finds nothing new and has no effect (A13). Before each
write the session, lock state, set of keyboards, hardware level and light are
read once more. After it, the
hardware level is read back; only a match counts as success.

If the user changes the level while a write is in progress, GNOME's value
differs from the one just set, and the user's choice is kept.

### Who changed the level?

| Observation | Meaning |
| --- | --- |
| GNOME confirms a value AutoKeyLight has set, also late or repeated | Ignored |
| GNOME announces a level that was left and is back again | User: manual override |
| GNOME announces a change (menu, shortcut, firmware key) | User: manual override |
| Nothing announced after 1 s, GNOME's cache agrees | GNOME's own idle dimming or restoring |
| Nothing announced after 1 s, GNOME's cache differs | Another program: manual override |
| No GNOME | Manual override |

The third row matters every day: GNOME switches the keyboard off when the
session is idle or locked and restores the old level afterwards, without
announcing either. Taking this for a user's choice would end automation at each screen
blank. While dimmed, nothing is written; after the restore, the light is judged
afresh. A drop counts as dimming until Mutter's idle time shows input after it.

Quick Settings and AutoKeyLight set the same property, so GNOME announces both
in the same way. `src/announcements.rs` tells them apart: one confirmation is
expected per write, in order; further ones with a value AutoKeyLight has used
are repeats. Any other announcement is a choice, even if the level is already
back where it was. So is leaving a level and returning to it within a second.

### Lock screen

Nothing is written while the screen is locked or blank, and the light sensor is
released. After unlocking, a fresh reading and the full stability time are
needed. Two indicators are used, and either is enough:

| Situation | logind `LockedHint` | GNOME screen shield active |
| --- | --- | --- |
| Lock animation (about 0.3 s) | yes | no |
| Locked, screen blank | yes | yes |
| Locked, lock screen visible | yes | no |
| Blank without a lock | no | yes |

A key pressed on the lock screen still counts as a manual choice.

### Devices that come and go

UPower announces keyboard backlights that are added or removed. In addition the
set is checked every 5 s, before each write and for each status. If a second
usable keyboard appears, automation stops and reports the ambiguity. When only
one is left, it starts over with a fresh reading. A manual choice and the
learned glow are dropped if it is a different keyboard. The same applies to IIO
sensors, which are searched again with each reading.

### Manual override

An override remembers the automatic target it was made against, including one
that was still counting down. It ends when a different target is stable for the
full time, or on `resume`. The hold band is not a target. An override survives
suspend, but not a restart of the service.

### Keyboard glow

See `src/glow.rs`. Each automatic change shows how far the reading steps up or
down with the keyboard, and how long that takes. A level is compensated by the
smaller of both steps, and only once both directions were seen with a similar
delay (within 1.5 s). This costs one extra off/on cycle.

- **Measuring time.** A step is measured until the next change, at most 10 s. A
  feedback loop changes the level only after the step has arrived, so this works
  for every stability time and for sensor delays up to 10 s.
- **While the light is on its way.** After a change of a level with known glow,
  a reading may contain the old or the new light. Until the known delay has
  passed, a target counts only if both readings of the situation agree.
- **Not glow.** Steps above 150 lux, and steps with different delays, are taken
  for room light. The estimate is also limited by the lowest reading seen at
  that level, which corrects a wrong one.
- **Damping.** Feedback that cannot be learned (slower, stronger or irregular)
  is limited by the engine. After the third time in a row that the keyboard has
  to turn brighter within 60 s, plus the stability time, of turning darker, the
  next step darker needs 30 s more, then 60 s, up to 10 minutes. Turning
  brighter is never delayed. A manual choice, `resume` or a normal interval
  ends this.

Damping deliberately departs from the plain 5 s of R3 in this one situation,
because R3 also demands that on/off cycles end.

### Freshness

- After suspend, a session switch or a lost sensor, readings and countdowns are
  dropped and the devices are discovered again.
- iio-sensor-proxy returns from `ClaimLight` after its first measurement if no
  other program uses the sensor.
- A steady sensor sends no signals, so the reading is confirmed every 10 s, and
  is stale after 30 s.
- Suspend is also detected by comparing `CLOCK_BOOTTIME` with
  `CLOCK_MONOTONIC`, in case logind's signal is late or lost.

### Power use

The sensor is released while the session is inactive or asleep. While active,
the process wakes every 5 s to compare the LED level (every 1 s without UPower,
which announces changes) and every 10 s to confirm the light. IIO sysfs has no
notification and is polled every 1 s. While the screen is locked, only the LED
level is checked, every 30 s. Failures are retried after 2, 4, 8 … 60 s.

### One controller

The bus name `io.github.phuocdon25.AutoKeyLight` is requested without
replacement, so a second instance in the same session exits. Sessions of
different users are separated by the active-session check. Other tools with the
same purpose cannot be detected reliably; their writes count as manual choices,
so AutoKeyLight yields instead of fighting.

### Dependencies

`zbus` (D-Bus), `clap` (command line), `serde` with `toml` and `serde_json`
(configuration and status), `rustix` (boot-time clock without unsafe code).
`tempfile` is used by tests only. The crate forbids unsafe code. Threads and a
channel replace an async application runtime: there is one sequence of events.

## Control interface

Session bus, object `/io/github/phuocdon25/AutoKeyLight`, interface
`io.github.phuocdon25.AutoKeyLight1`: `Status() → s` (JSON), `Pause()`,
`Resume()`. A pause is kept in `$XDG_RUNTIME_DIR/autokeylight/paused`. Systemd
keeps that directory when the service is restarted, also after a crash or an
upgrade, and removes it when the service is stopped, as at logout.

## Prior work

- **kb-autolight** (MIT): the idea of learning keyboard glow from a reading that
  turns dark right after switching off, and of yielding to other writers. Not
  taken: switching off at start, first-match device selection, raw thresholds,
  and restoring a level that something else changed.
- **wluma** (ISC): preferring iio-sensor-proxy and checking its unit, the IIO
  attribute names, LED discovery by `kbd_backlight`, and logind as a fallback.
  Not taken: a missing or zero scale treated as 1, intensity channels as light
  level, writes without waiting for the reply, and udev group permissions.

Both were studied at the revisions linked in the README. No code was copied.
