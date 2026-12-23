#!/bin/bash
# Installs the package in a disposable container that runs systemd, "logs in"
# twice, and removes it again. Covers A1 and the uninstall part of A8 as far
# as possible without a desktop and hardware.
#
# Usage: tests/package/run.sh path/to/autokeylight_*.deb
#
# The host is not touched: the container's /sys/class/leds is an empty
# in-memory filesystem holding one fake keyboard.
set -euo pipefail

deb=$(realpath "$1")
here=$(dirname "$(realpath "$0")")
name=autokeylight-package-test-$$
image=autokeylight-package-test

docker build -q -t "$image" "$here" >/dev/null
docker run -d -e container=docker --name "$name" --cgroupns=private --cap-add SYS_ADMIN \
    --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
    --tmpfs /run --tmpfs /run/lock --tmpfs /tmp --tmpfs /sys/class/leds \
    -v "$deb:/autokeylight.deb:ro" -v "$here:/test:ro" "$image" >/dev/null
trap 'docker rm -f "$name" >/dev/null' EXIT

root() { docker exec "$name" bash -c "$1"; }
user() {
    docker exec -u ubuntu -e XDG_RUNTIME_DIR=/run/user/1000 \
        -e DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus "$name" bash -c "$1"
}
fail() {
    echo "FAIL: $1"
    docker logs --tail 5 "$name" 2>&1 || true
    root "journalctl -n 30 --no-pager" || true
    user "journalctl --user -n 30 --no-pager; systemctl --user status autokeylight" || true
    exit 1
}
check() { # description, command that must succeed within 15 s
    for _ in $(seq 60); do
        if eval "$2" >/dev/null 2>&1; then echo "ok: $1"; return; fi
        sleep 0.25
    done
    fail "$1"
}
# Unit files of the system and of all users, without those of this test.
units() {
    root "for scope in --system --global; do systemctl \$scope list-unit-files --no-legend; done" |
        grep -vE '^(autokeylight|mock-|fake-login)' | sort
}

check "container booted" "root 'systemctl is-system-running | grep -E \"running|degraded\"'"
root 'mkdir /sys/class/leds/fake::kbd_backlight && cd "$_" && echo 2 >max_brightness && echo 0 >brightness'

echo "== install"
before=$(units)
root "DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends /autokeylight.deb >/dev/null 2>&1"
check "enabled for all users" "root 'systemctl --global is-enabled autokeylight.service'"
check "no other unit changed" '[ "$(units)" = "$before" ]'
check "no udev rules, groups, setuid or system service" \
    "root '! dpkg -L autokeylight | grep -E \"udev|sysusers|tmpfiles|/systemd/system/\" && ! find /usr/bin/autokeylight -perm /6000 | grep .'"

# Everything the service talks to on the system bus is a mock on another bus.
root 'mkdir -p /run/mock /run/systemd/user/autokeylight.service.d && chown -R ubuntu /run/mock /sys/class/leds/fake::kbd_backlight
printf "[Service]\nEnvironment=DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/mock/bus\n" >/run/systemd/user/autokeylight.service.d/mock.conf
printf "[Unit]\nBindsTo=graphical-session.target\nBefore=graphical-session.target\n" >/run/systemd/user/fake-login.target
systemd-run -q --uid=ubuntu --unit=mock-bus dbus-daemon --config-file=/usr/share/dbus-1/session.conf --nofork --nopidfile --address=unix:path=/run/mock/bus
for _ in $(seq 40); do [ -S /run/mock/bus ] && break; sleep 0.1; done
systemd-run -q --uid=ubuntu --unit=mock-services --setenv=DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/mock/bus python3 /test/mock_system.py
systemctl start user@1000.service'

running='[ "$(root "pgrep -xc autokeylight")" = 1 ]'
stopped='! root "pgrep -x autokeylight"'
for login in 1 2; do
    echo "== login $login"
    root "echo 0 >/sys/class/leds/fake::kbd_backlight/brightness"
    user "systemctl --user start fake-login.target"
    check "service active" "user 'systemctl --user is-active autokeylight.service'"
    check "exactly one process" "$running"
    check "it runs as the user" "root 'pgrep -u ubuntu -x autokeylight'"
    check "status names both devices" \
        "user 'autokeylight status' | tee /dev/stderr | grep -A9 iio-sensor-proxy | grep fake::kbd_backlight"
    check "keyboard turned on" "root 'grep -x 2 /sys/class/leds/fake::kbd_backlight/brightness'"
    if [ "$login" = 1 ]; then
        user "autokeylight pause"
        user "systemctl --user restart autokeylight.service"
        check "pause survives a restart" "user 'autokeylight status --json' | grep '\"mode\":\"paused\"'"
        user "systemctl --user stop graphical-session.target"
        check "stops at logout" "$stopped"
    else
        check "pause ended with the logout" "user 'autokeylight status --json' | grep '\"mode\":\"automatic\"'"
    fi
done

echo "== upgrade while running"
old=$(root "pgrep -x autokeylight")
root "DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --reinstall /autokeylight.deb >/dev/null 2>&1"
check "restarted once" "$running && [ \"\$(root 'pgrep -x autokeylight')\" != $old ]"

echo "== remove while running"
root "apt-get remove -y -qq autokeylight >/dev/null 2>&1"
check "no controller left" "$stopped"
check "level untouched" "root 'grep -x 2 /sys/class/leds/fake::kbd_backlight/brightness'"
root "apt-get purge -y -qq autokeylight >/dev/null 2>&1"
check "nothing enabled any more" "root '! find /etc/systemd /var/lib/systemd -name \"*autokeylight*\" | grep .'"
check "other units unchanged" '[ "$(units)" = "$before" ]'
echo "PASS"
