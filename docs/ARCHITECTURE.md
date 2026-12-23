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

Quick Settings and AutoKeyLight set the same property, so GNOME announces both in
the same way, and it repeats an announcement whenever the same value is set
again. An announcement alone is therefore no proof of a change. But a change that
really happened is reported twice, independently: by GNOME, and by UPower, which
did the write. `src/announcements.rs` uses this:

- One confirmation per write is expected from each service, in order.
- A value AutoKeyLight never set is a choice.
- If the hardware is at another level than expected, somebody changed it.
- If it is where it was, a value AutoKeyLight has used before counts as a detour
  (the user left the level and came back) only if both services report it within
  a second and neither report is an expected confirmation.

**What remains ambiguous.** If both services repeated the same old value within a
second, this could not be told from a real detour, since the messages are
identical. Neither service does so: each sends one message per write. If it
happened anyway, it would count as a choice, because undoing a real choice is
worse; `autokeylight resume` or the next change of the light ends it.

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
one is left, it starts over with a fresh reading. The same applies to IIO sensors,
which are searched again with each reading.

A name such as `platform::kbd_backlight` does not identify a keyboard. After a
suspend or a reconnection, the keyboard counts as the same one if the kernel has
kept its registration, or if the hardware is provably the same: by Bluetooth
address, by USB model and serial number, or by its place in the system if it is
built in. Many USB keyboards have no serial number. They, and everything else
that cannot be identified, count as replaced. A replaced keyboard starts afresh:
the manual choice, learned glow and expected confirmations are dropped.

### Manual override

An override remembers the automatic target it was made against, including one
that was still counting down. It ends when a different target is stable for the
full time, or on `resume`. The hold band is not a target. An override survives
suspend, but not a restart of the service.

### Keyboard glow

See `src/glow.rs` and `Engine::stable_at`. Each automatic change shows how far
the reading steps up or down with the keyboard, and after what delay. Once both
directions were seen, the level is compensated by the smaller step. In the usual
case this costs one extra off/on cycle, after which nothing changes any more.

Room light that happens to be switched with the same delay looks exactly the
same, so an estimate has to earn its trust:

| Evidence | Treatment |
| --- | --- |
| Both steps within 0.8 s of the change, up to 150 lux | Trusted at once: nobody switches a lamp that fast, twice |
| Both steps with the same delay (within 1.5 s or a fifth), up to 120 s | Provisional |
| Similar steps with varying delays, three times in a row | Provisional |
| Larger steps, if slow | Room light |

A provisional estimate is dropped as soon as a prediction fails: light arrives
too early, or does not arrive at all. If it alone keeps the keyboard on for 60 s,
the keyboard is switched off once to see whether the light goes with it. If so,
the estimate is trusted; if not, it is dropped, and the keyboard is already off.
A reading below the estimate corrects even a trusted one.

After two reversals within about two minutes of each other, light may still be on
its way to a slow sensor. Further changes then also wait until the reading has
clearly moved since the last change, and is steady (at most 30 s). A lamp does
both at once, so light in the room keeps its 5 s. This is judged by the time since
the last change and ends by itself; there is no lasting penalty.

**What remains ambiguous.** A lamp of up to 150 lux that is switched on and off
several times, each time equally long after the keyboard, cannot be told from
glow by watching. It delays one switch-off by up to about 65 s; then the
experiment settles it. Only if all these switches follow within 0.8 s is the
mistake trusted without an experiment. It then ends when the room gets dark
once, when it gets brighter by another 60 lux, or on `resume`.

**What was simulated.** Delays up to 90 s, gradual sensors, irregular delays, and
random combinations of these with noise, four brightness ranges and stability
times from 1 to 20 s. Typical laptops settle after 3 to 5 changes. Extreme
combinations (delays above 25 s on a gradual sensor) can take many more,
increasingly rare attempts, up to an hour. After that no change occurred.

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
