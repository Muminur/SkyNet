"""The desktop's half of xdg-desktop-portal for the Wayland test: a user who
always shares the whole screen.

    python3 portal_backend.py

GNOME's own portal backend shows a dialog, and nobody is there to click in it.
This one answers xdg-desktop-portal's ScreenCast calls at once, and asks
Mutter (org.gnome.Mutter.ScreenCast) to record its main monitor, as GNOME's
backend does after the click. The picture and the PipeWire stream are Mutter's.
"""

import sys

from gi.repository import Gio, GLib

NAME = "org.freedesktop.impl.portal.desktop.skynet_test"
MUTTER = "org.gnome.Mutter.ScreenCast"
MONITOR = 1
CURSOR_HIDDEN, CURSOR_EMBEDDED = 1, 2
PROPERTIES = {"AvailableSourceTypes": MONITOR, "AvailableCursorModes": CURSOR_HIDDEN | CURSOR_EMBEDDED, "version": 5}

XML = """
<node>
  <interface name="org.freedesktop.impl.portal.ScreenCast">
    <method name="CreateSession">
      <arg type="o" direction="in"/><arg type="o" direction="in"/><arg type="s" direction="in"/>
      <arg type="a{sv}" direction="in"/><arg type="u" direction="out"/><arg type="a{sv}" direction="out"/>
    </method>
    <method name="SelectSources">
      <arg type="o" direction="in"/><arg type="o" direction="in"/><arg type="s" direction="in"/>
      <arg type="a{sv}" direction="in"/><arg type="u" direction="out"/><arg type="a{sv}" direction="out"/>
    </method>
    <method name="Start">
      <arg type="o" direction="in"/><arg type="o" direction="in"/><arg type="s" direction="in"/>
      <arg type="s" direction="in"/>
      <arg type="a{sv}" direction="in"/><arg type="u" direction="out"/><arg type="a{sv}" direction="out"/>
    </method>
    <property name="AvailableSourceTypes" type="u" access="read"/>
    <property name="AvailableCursorModes" type="u" access="read"/>
    <property name="version" type="u" access="read"/>
  </interface>
  <interface name="org.freedesktop.impl.portal.Session">
    <method name="Close"/>
    <signal name="Closed"/>
    <property name="version" type="u" access="read"/>
  </interface>
</node>
"""


def main():
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    screencast, session = Gio.DBusNodeInfo.new_for_xml(XML).interfaces
    # Session path: its cursor mode, Mutter's session once started, its object.
    sessions = {}

    def mutter(path, interface, method, args=None, reply=None):
        reply = GLib.VariantType(reply) if reply else None
        return bus.call_sync(MUTTER, path, interface, method, args, reply, Gio.DBusCallFlags.NONE, 5000, None)

    def start(session_path, invocation):
        ours = sessions[session_path]
        mode = 1 if ours["cursor"] == CURSOR_EMBEDDED else 0
        cast = mutter("/org/gnome/Mutter/ScreenCast", MUTTER, "CreateSession", GLib.Variant("(a{sv})", ({},)), "(o)")
        ours["mutter"] = cast.unpack()[0]
        # No connector: the main monitor.
        args = GLib.Variant("(sa{sv})", ("", {"cursor-mode": GLib.Variant("u", mode)}))
        stream = mutter(ours["mutter"], MUTTER + ".Session", "RecordMonitor", args, "(o)").unpack()[0]

        def added(_bus, _sender, _path, _interface, _signal, node):
            bus.signal_unsubscribe(subscription)
            get = GLib.Variant("(ss)", (MUTTER + ".Stream", "Parameters"))
            known = mutter(stream, "org.freedesktop.DBus.Properties", "Get", get, "(v)").unpack()[0]
            shared = {"source_type": GLib.Variant("u", MONITOR)}
            for key in ("position", "size"):
                if key in known:
                    shared[key] = GLib.Variant("(ii)", known[key])
            print(f"shared: node {node.unpack()[0]}, {known}", flush=True)
            streams = GLib.Variant("a(ua{sv})", [(node.unpack()[0], shared)])
            invocation.return_value(GLib.Variant("(ua{sv})", (0, {"streams": streams})))

        subscription = bus.signal_subscribe(
            MUTTER, MUTTER + ".Stream", "PipeWireStreamAdded", stream, None, Gio.DBusSignalFlags.NONE, added
        )
        mutter(ours["mutter"], MUTTER + ".Session", "Start")

    def called(_bus, _sender, path, _interface, method, args, invocation):
        print(method, args.unpack(), flush=True)
        try:
            if method == "Close":
                ours = sessions.pop(path)
                bus.unregister_object(ours["object"])
                if "mutter" in ours:
                    mutter(ours["mutter"], MUTTER + ".Session", "Stop")
                invocation.return_value(None)
                return
            session_path = args.unpack()[1]
            if method == "CreateSession":
                registered = bus.register_object(session_path, session, called, lambda *_: GLib.Variant("u", 1), None)
                sessions[session_path] = {"object": registered, "cursor": CURSOR_HIDDEN}
            elif method == "SelectSources":
                sessions[session_path]["cursor"] = args.unpack()[3].get("cursor_mode", CURSOR_HIDDEN)
            else:
                start(session_path, invocation)  # answers later
                return
            invocation.return_value(GLib.Variant("(ua{sv})", (0, {})))
        except (GLib.Error, KeyError) as exc:
            print(f"{method} failed: {exc!r}", flush=True)
            invocation.return_dbus_error("org.freedesktop.DBus.Error.Failed", repr(exc))

    def read(_bus, _sender, _path, _interface, name):
        return GLib.Variant("u", PROPERTIES[name])

    bus.register_object("/org/freedesktop/portal/desktop", screencast, called, read, None)
    Gio.bus_own_name_on_connection(bus, NAME, Gio.BusNameOwnerFlags.NONE, None, None)
    GLib.MainLoop().run()
    return 0


if __name__ == "__main__":
    sys.exit(main())
