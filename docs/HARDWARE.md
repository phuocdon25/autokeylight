# Hardware compatibility

## Requirements

- A keyboard LED in `/sys/class/leds` whose name contains `kbd_backlight`, with
  a `max_brightness` of at least 1. Any range works; on/off keyboards use 1 for
  both lit states.
- An ambient light sensor that iio-sensor-proxy reports in lux, or an IIO
  device with `in_illuminance_input`, or with `in_illuminance_raw` and
  `in_illuminance_scale` (also with an index, such as `in_illuminance0_raw`).

## Not supported

| Hardware | Reason |
| --- | --- |
| RGB keyboards (`multi_intensity`) | Out of scope for this release |
| Backlights controlled only by firmware or a vendor tool | Not visible to Linux |
| Sensors in "vendor" units, or raw values without a scale | Lux unknown |
| Intensity-only sensors (`in_intensity_*`) | No defined relation to lux |
| Several keyboards or IIO sensors | Must be chosen in the configuration |

## Check a laptop

These commands only read:

```sh
grep . /sys/class/leds/*kbd_backlight*/{brightness,max_brightness}
busctl get-property net.hadess.SensorProxy /net/hadess/SensorProxy net.hadess.SensorProxy HasAmbientLight LightLevelUnit LightLevel
busctl --user get-property org.gnome.SettingsDaemon.Power /org/gnome/SettingsDaemon/Power org.gnome.SettingsDaemon.Power.Keyboard Brightness Steps
```

## Known devices

| Device | Interfaces found | Automatic control on the device |
| --- | --- | --- |
| Lenovo ThinkBook 16 G6+ AHP (README reference) | `platform::kbd_backlight` 0–2, IIO light sensor, per README | **Not verified** |
| Development machine, Ubuntu 26.04.1 | `platform::kbd_backlight` 0–2; proxy reports lux; raw 328 × scale 0.1 = 32.8 lux, close to the proxy's 30.3 lux read at another moment; GNOME reports 3 steps | **Not verified** (read only) |

To add a device, follow the manual verification in [TESTING.md](TESTING.md).
