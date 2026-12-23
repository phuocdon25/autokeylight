# Installation

For Ubuntu 26.04 LTS with GNOME.

## Install

```sh
sudo apt install ./autokeylight_0.1.0_amd64.deb
```

The service starts at the next login. To start it now:

```sh
systemctl --user daemon-reload
systemctl --user start autokeylight.service
autokeylight status
```

No configuration, group change or reboot is needed. If you use another tool for
the same purpose (kb-autolight, wluma, clight), disable it first.

## Use

| Command | Effect |
| --- | --- |
| `autokeylight status` | Sensor, light, keyboard, level, mode and problems. `--json` for scripts. |
| `autokeylight pause` | Leaves the brightness alone until `resume` or logout. Survives a restart of the service, but not `systemctl --user stop`. |
| `autokeylight resume` | Automatic control again; also ends a manual override. |

Brightness keys and the Keyboard control in Quick Settings work as before. A
level you choose stays until the light calls for a different one for 5 seconds.

## Configure (optional)

```sh
mkdir -p ~/.config/autokeylight
cp /usr/share/doc/autokeylight/examples/config.toml ~/.config/autokeylight/
systemctl --user restart autokeylight.service
```

## Disable for one user

```sh
systemctl --user mask --now autokeylight.service
```

`unmask` reverts this.

## Uninstall

```sh
sudo apt purge autokeylight
```

This stops the service for all logged-in users and leaves the current
brightness. Your file in `~/.config/autokeylight` is kept.

## Build the package

```sh
sudo apt install build-essential debhelper cargo dbus-daemon
dpkg-buildpackage --no-sign --build=binary
```

Cargo downloads the crates pinned in `Cargo.lock`, so the build needs network
access. The package is written to the parent directory.
