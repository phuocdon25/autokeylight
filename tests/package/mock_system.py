"""Mock iio-sensor-proxy, UPower and logind on the bus given by the
environment. The LED they control is the fake one in /sys/class/leds."""

import dbus
import dbus.mainloop.glib
import dbusmock
from gi.repository import GLib

LED = "/sys/class/leds/fake::kbd_backlight"
KBD = "org.freedesktop.UPower.KbdBacklight"
OBJECT = "/org/freedesktop/UPower/KbdBacklight/fakeookbd_backlight"
SESSION = "org.freedesktop.login1.Session"

dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
bus = dbus.SystemBus()


def serve(name, path, interface, properties, methods):
    bus_name = dbus.service.BusName(name, bus, do_not_queue=True)
    mock = dbusmock.DBusMockObject(bus_name, path, interface, properties)
    mock.AddMethods(interface, methods)
    return mock


mocks = [
    serve(
        "net.hadess.SensorProxy",
        "/net/hadess/SensorProxy",
        "net.hadess.SensorProxy",
        {"HasAmbientLight": True, "LightLevelUnit": "lux", "LightLevel": 5.0},
        [("ClaimLight", "", "", ""), ("ReleaseLight", "", "", "")],
    ),
    serve(
        "org.freedesktop.login1",
        "/org/freedesktop/login1/session/auto",
        SESSION,
        {
            "Active": True,
            "Remote": False,
            "Class": "user",
            "LockedHint": False,
            "Seat": dbus.Struct(("seat0", dbus.ObjectPath("/seat")), signature="so"),
        },
        [],
    ),
    serve(
        "org.freedesktop.UPower",
        "/org/freedesktop/UPower",
        "org.freedesktop.UPower",
        {},
        [("EnumerateKbdBacklights", "", "ao", f"ret = ['{OBJECT}']")],
    ),
]
mocks[-1].AddObject(
    OBJECT,
    KBD,
    {"NativePath": LED},
    [("SetBrightness", "i", "", f"open('{LED}/brightness', 'w').write(str(args[0]))")],
)
GLib.MainLoop().run()
