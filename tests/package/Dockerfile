# A disposable Ubuntu with systemd, for tests/package/run.sh.
FROM ubuntu:26.04
RUN apt-get update -qq \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    systemd systemd-sysv dbus dbus-user-session libpam-systemd \
    iio-sensor-proxy upower python3-dbusmock procps >/dev/null \
 && systemctl mask systemd-udevd.service systemd-networkd.service \
    systemd-resolved.service iio-sensor-proxy.service upower.service
# ubuntu:26.04 already has the user "ubuntu" with uid 1000.
# Docker mounts the container's own cgroup tree read-only; systemd needs it.
CMD ["bash", "-c", "mount -o remount,rw /sys/fs/cgroup && exec /sbin/init"]
