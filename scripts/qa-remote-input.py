#!/usr/bin/python3
"""Real input for QA: plays a script into a (sandboxed, headless) GNOME Shell through
org.gnome.Mutter.RemoteDesktop, so events travel compositor -> Wayland -> GDK -> GTK.

Usage: qa-remote-input.py probe | qa-remote-input.py script <file>

Script lines:
  move DX DY            relative pointer motion (move -6000 -6000 parks it at 0,0)
  axis DX DY FLAGS      scroll; FLAGS 4 = finger (touchpad), 5 = finger + finish
  button CODE 1|0       press/release (272 left, 273 right)
  sleep MS | say TEXT | touch FILE | waitfile FILE | exec FILE

Mutter ends a remote-desktop session when the D-Bus connection that created it closes,
so one process holds the session for the whole script. Run only inside
a sandboxed headless GNOME Shell session: on the live desktop this would move the real pointer.
"""
import sys, time
from gi.repository import Gio, GLib

D = "org.gnome.Mutter.RemoteDesktop"
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)

def call(path, iface, method, args=None, sig=None):
    return bus.call_sync(D, path, iface, method, args, sig, Gio.DBusCallFlags.NONE, 5000, None)

def session():
    r = call("/org/gnome/Mutter/RemoteDesktop", D, "CreateSession", None, GLib.VariantType("(o)"))
    path = r.unpack()[0]
    call(path, D + ".Session", "Start")
    return path

def run(path, lines):
    S = D + ".Session"
    for line in lines:
        parts = line.split()
        if not parts or parts[0].startswith("#"):
            continue
        cmd = parts[0]
        if cmd == "move":
            call(path, S, "NotifyPointerMotionRelative", GLib.Variant("(dd)", (float(parts[1]), float(parts[2]))))
        elif cmd == "axis":
            call(path, S, "NotifyPointerAxis", GLib.Variant("(ddu)", (float(parts[1]), float(parts[2]), int(parts[3]))))
        elif cmd == "button":
            call(path, S, "NotifyPointerButton", GLib.Variant("(ib)", (int(parts[1]), parts[2] == "1")))
        elif cmd == "sleep":
            time.sleep(int(parts[1]) / 1000)
        elif cmd == "say":
            print(" ".join(parts[1:]), flush=True)
        elif cmd == "waitfile":
            deadline = time.time() + 60
            import os
            while not os.path.exists(parts[1]) and time.time() < deadline:
                time.sleep(0.1)
            print("waitfile", parts[1], os.path.exists(parts[1]), flush=True)
        elif cmd == "touch":
            open(parts[1], "w").close()
        elif cmd == "exec":
            # run a nested script whose lines come from a file (written by the app)
            run(path, open(parts[1]).read().splitlines())

if __name__ == "__main__":
    import os
    if os.environ.get("GUI_SANDBOX") != "shell":
        sys.exit("qa-remote-input: refusing to run outside a sandboxed headless GNOME Shell session")
    p = session()
    print("session", p, flush=True)
    if sys.argv[1] == "probe":
        run(p, ["move -50 -50", "axis 0 10 4", "axis 0 0 5", "say ok"])
    else:
        run(p, open(sys.argv[2]).read().splitlines())
    call(p, D + ".Session", "Stop")
