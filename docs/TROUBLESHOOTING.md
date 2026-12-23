# Troubleshooting

Start with `autokeylight status`. The log has the history:

```sh
journalctl --user -u autokeylight.service -b
```

| Status or symptom | What to do |
| --- | --- |
| "the service is not running" | `systemctl --user start autokeylight.service`. If it stops again, the log says why. |
| "invalid configuration …" | Fix or remove `~/.config/autokeylight/config.toml`, then restart the service. |
| "no keyboard backlight found" | Linux does not see one. Look in `/sys/class/leds`; a newer kernel may help. |
| "several keyboard backlights found" | Set `keyboard` in the configuration, or unplug the other keyboard. Automation continues by itself. |
| "… is an RGB backlight" | Not supported in this release. |
| "no usable light sensor" | The message lists what was tried. Check `systemctl status iio-sensor-proxy` and `monitor-sensor`. |
| "… units instead of lux", "has no scale" | The sensor is not calibrated in lux. Not supported. |
| "Not Authorized" for the sensor | Only the active local session may use it. Log in at the machine, not over SSH. |
| "cannot set …" or "accepted level … but stayed" | The driver or a service refused. Try the slider in Quick Settings. Retried at most every 60 s. |
| Mode "manual override" that you did not choose | Another program changes the keyboard. Look for kb-autolight, wluma, clight or scripts. |
| Mode "inactive" | Another user's session is in front, or this is a remote session. |
| GNOME sync: not available | gnome-settings-daemon is not running, manages no keyboard, or several keyboards exist. Automation works, but the menu is not updated. |
| GNOME sync: no (it shows …) | Another program changed the keyboard without telling GNOME. The next automatic change corrects the menu. |
| "waiting (the screen is locked or blank)" | Intended. Automation continues after unlocking. |
| "… but GNOME shows …" | GNOME did not take over the level. Retried automatically; log out and in if it stays. |
| Nothing happens between 40 and 60 lux | Intended: this range keeps the level. |
| The keyboard went off and on once or twice, then stayed on | It learned how much light the keys add to the sensor. |
| It takes about a minute to switch off, once | A lamp was switched several times in step with the keyboard, which looks like the keys lighting the sensor. It is found out by itself; `resume` does it at once. |
| A manual choice was lost after replugging a USB keyboard | Without a serial number it cannot be recognised, so it counts as a new keyboard. |
| It stays on in a bright room | `autokeylight resume` forgets what was learned. Please report it with the status output. |
| The Keyboard switch shows "off" after a keyboard shortcut turned it on | gnome-settings-daemon 50.0 reports 0 % from its `Toggle` action in both directions. `autokeylight status` is right, and the next change corrects the menu. |
