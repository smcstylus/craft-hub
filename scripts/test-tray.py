#!/usr/bin/env python3
# Craft Hub – opt-in tray smoke test on a private X server and D-Bus.
#
# @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
# @copyright Copyright (c) 2026 Mihai Calin Simion
# @license   MIT, see the LICENSE file
# @link      https://github.com/smcstylus/craft-hub
"""Opt-in Linux GUI smoke: private D-Bus/Xvfb, temporary XDG, no network/login.

Run /usr/bin/python3 scripts/test-tray.py [target/debug/craft-hub].
Requires the system python3-dbus/python3-gi/python3-xlib and Xvfb packages.
The mock implements a panel's public SNI/DBusMenu protocol, not a real desktop.
"""
import os
import pathlib
import subprocess
import sys
import tempfile
import threading
import time


def main():
    binary = str(pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/craft-hub").resolve())
    if os.environ.get("CRAFT_HUB_PRIVATE_TRAY_TEST") != "1":
        env = dict(os.environ, CRAFT_HUB_PRIVATE_TRAY_TEST="1")
        # The sentinel is used only by this script, never by the application.
        subprocess.run(["dbus-run-session", "--", "xvfb-run", "-a", "-s", "-screen 0 1440x1000x24",
                        sys.executable, __file__, binary], env=env, check=True, timeout=90)
        return

    import dbus
    import dbus.service
    from dbus.mainloop.glib import DBusGMainLoop
    from gi.repository import GLib
    from Xlib import X, display, protocol

    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    assert not bus.name_has_owner("org.kde.StatusNotifierWatcher"), "Refusing an existing desktop tray"
    name = dbus.service.BusName("org.kde.StatusNotifierWatcher", bus)
    loop = GLib.MainLoop()

    class Watcher(dbus.service.Object):
        def __init__(self):
            super().__init__(bus, "/StatusNotifierWatcher")
            self.items = []

        @dbus.service.method("org.kde.StatusNotifierWatcher", in_signature="s", out_signature="")
        def RegisterStatusNotifierItem(self, service):
            self.items.append(str(service))

        @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="ss", out_signature="v")
        def Get(self, interface, prop):
            return self.GetAll(interface)[prop]

        @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="s", out_signature="a{sv}")
        def GetAll(self, _interface):
            return {"IsStatusNotifierHostRegistered": dbus.Boolean(True),
                    "RegisteredStatusNotifierItems": dbus.Array(self.items, signature="s"),
                    "ProtocolVersion": dbus.Int32(0)}

    watcher = Watcher()
    threading.Thread(target=loop.run, daemon=True).start()
    screen = display.Display()
    root = screen.screen().root

    def wait_for(predicate, timeout=8):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.05)
        raise AssertionError("Timed out waiting for the expected tray/window state")

    def window():
        for child in root.query_tree().children:
            if child.get_wm_class() == ("craft-hub", "local.craft.hub") or child.get_wm_name() == "Craft Hub":
                return child
        return None

    def visible(win):
        screen.sync()
        return win.get_attributes().map_state == X.IsViewable

    def close(win):
        win.send_event(protocol.event.ClientMessage(window=win, client_type=screen.intern_atom("WM_PROTOCOLS"),
                      data=(32, [screen.intern_atom("WM_DELETE_WINDOW"), X.CurrentTime, 0, 0, 0])), event_mask=0)
        screen.flush()

    with tempfile.TemporaryDirectory(prefix="craft-hub-tray-smoke-") as directory:
        env = dict(os.environ, XDG_CONFIG_HOME=directory + "/config", XDG_DATA_HOME=directory + "/data",
                   XDG_CACHE_HOME=directory + "/cache", LIBGL_ALWAYS_SOFTWARE="1",
                   CRAFT_HUB_SCREENSHOT_TRAY="1", CRAFT_HUB_SCREENSHOT_LANGUAGE="en")
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("CRAFT_HUB_SCREENSHOT_TAB", None)

        def start():
            # Screenshot mode skips online startup/account checks and real credentials.
            return subprocess.Popen([binary, "--screenshot", directory + "/screen.png"], env=env,
                                    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)

        app = start()
        try:
            win = wait_for(window)
            wait_for(lambda: visible(win))
            service = wait_for(lambda: watcher.items and watcher.items[-1])
            obj = bus.get_object(service, "/StatusNotifierItem")
            properties = dbus.Interface(obj, "org.freedesktop.DBus.Properties")
            assert properties.Get("org.kde.StatusNotifierItem", "Id") == "local.craft.hub"
            pixmaps = properties.Get("org.kde.StatusNotifierItem", "IconPixmap")
            assert len(pixmaps) and len(pixmaps[0][2]) == pixmaps[0][0] * pixmaps[0][1] * 4
            menu_path = properties.Get("org.kde.StatusNotifierItem", "Menu")
            menu = dbus.Interface(bus.get_object(service, menu_path), "com.canonical.dbusmenu")
            _, layout = menu.GetLayout(0, -1, [])
            items = {str(child[1]["label"]): int(child[0]) for child in layout[2]}
            assert list(items) == ["Show", "About", "Quit"], items
            def click(label):
                menu.Event(items[label], "clicked", dbus.Int32(0), dbus.UInt32(0))
            close(win)
            wait_for(lambda: not visible(win))
            assert app.poll() is None, "X must keep the process running"
            click("Show")
            wait_for(lambda: visible(win))
            close(win)
            wait_for(lambda: not visible(win))
            click("About")
            wait_for(lambda: visible(win))
            close(win)
            wait_for(lambda: not visible(win))
            click("Quit")
            assert app.wait(timeout=8) == 0
            print("PASS: real SNI registration/icon/menu; X hides, Show/About restore, Quit exits")
        finally:
            if app.poll() is None:
                app.terminate()
                app.wait(timeout=8)
            errors = app.stderr.read()
            if app.returncode:
                print(errors, file=sys.stderr)

        watcher.items.clear()
        app = start()
        try:
            win = wait_for(window)
            wait_for(lambda: watcher.items and visible(win))
            close(win)
            wait_for(lambda: not visible(win))
            bus.release_name(name.get_name())
            wait_for(lambda: visible(win))
            assert app.poll() is None
            close(win)
            assert app.wait(timeout=8) == 0
            print("PASS: lost tray restores hidden window; X exits when tray is unavailable")
        finally:
            if app.poll() is None:
                app.terminate()
                app.wait(timeout=8)
        # Startup without a panel is also a normal, non-stranding fallback.
        app = start()
        try:
            win = wait_for(window)
            wait_for(lambda: visible(win))
            close(win)
            assert app.wait(timeout=8) == 0
            print("PASS: no tray at startup leaves normal close behavior")
        finally:
            if app.poll() is None:
                app.terminate()
                app.wait(timeout=8)
    loop.quit()


if __name__ == "__main__":
    main()
