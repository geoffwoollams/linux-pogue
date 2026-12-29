"""Several copies side by side, and whose the controllers are: players.py PROGRAM GAME FOLDER PADS-LIBRARY
GAME is tests/game.rs. To be run on an X11 display of its own without a window manager, in a mount namespace with an empty /dev/input.
The controllers are made up (pads.c) and nothing else sees them. A copy's menu is open while it keeps its controllers from the game."""
import ctypes
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time

program, game, work, library = sys.argv[1:]
passed = failed = 0
KEY, KEPT, EAST, SELECT, HOME = 1, 0xFFFF, 0x131, 0x13a, 0x13c


def check(good, what):
    global passed, failed
    if good:
        passed += 1
    else:
        failed += 1
        print("FAILED: players:", what, flush=True)


def until(true, seconds=30):
    end = time.time() + seconds
    while not true():
        if time.time() > end: return False
        time.sleep(0.05)
    return True


class Pad:
    def __init__(self, number, port): self.plug(number, port)

    def plug(self, number, port):
        self.node, self.open, self.kept = f"event{number}", [], set()
        self.place = f"{work}/sys/usb1/{port}/{port}:1.0/input/input{number}"
        os.makedirs(self.place)
        for name, text in ("uniq", ""), ("phys", f"usb-{port}/input0"):
            with open(f"{self.place}/{name}", "w") as file: file.write(text + "\n")
        os.makedirs(f"{self.place}/id")
        for name, text in ("bustype", "0003"), ("vendor", "1209"), ("product", "0001" if number < 50 else "0002"), ("version", "0001"):
            with open(f"{self.place}/id/{name}", "w") as file: file.write(text + "\n")
        with open(f"{self.place}/name", "w") as file: file.write("Made-up Pad\n")
        os.makedirs(f"/sys/class/input/{self.node}")
        os.symlink(self.place, f"/sys/class/input/{self.node}/device")
        self.door = socket.socket(socket.AF_UNIX)
        self.door.bind(f"/dev/input/{self.node}")
        self.door.listen(50)
        threading.Thread(target=self.serve, args=(self.door,), daemon=True).start()
        os.chmod(f"/dev/input/{self.node}", 0o600)  # programs look again when a node's rights change, as udev does

    def unplug(self):
        os.unlink(f"/dev/input/{self.node}")
        os.unlink(f"/sys/class/input/{self.node}/device")
        os.rmdir(f"/sys/class/input/{self.node}")
        self.door.shutdown(socket.SHUT_RDWR)
        for each in list(self.open): each.shutdown(socket.SHUT_RDWR)
        shutil.rmtree(self.place)

    def serve(self, door):
        while True:
            try: caller, _ = door.accept()
            except OSError: return
            self.open.append(caller)
            threading.Thread(target=self.hear, args=(caller,), daemon=True).start()

    def hear(self, caller):
        pid = struct.unpack("iii", caller.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[0]
        try:
            while data := caller.recv(24):
                if len(data) == 24:
                    _, _, kind, _, value = struct.unpack("qqHHi", data)
                    if kind == KEPT: (self.kept.add if value else self.kept.discard)(pid)
        except ConnectionResetError: pass  # (its program ended with something unread)
        self.kept.discard(pid)
        self.open.remove(caller)
        caller.close()

    def button(self, button, down):
        now = time.clock_gettime_ns(time.CLOCK_MONOTONIC) // 1000
        data = struct.pack("qqHHi", now // 10**6, now % 10**6, KEY, button, down) + struct.pack("qqHHi", 0, 0, 0, 0, 0)
        for each in list(self.open):
            try: each.sendall(data)
            except OSError: pass  # (its program is just ending)
        time.sleep(0.15)

    def chord(self):
        self.button(SELECT, 1), self.button(EAST, 1)
        time.sleep(0.5)  # (a computer that is busy reads late, and then sees only what is held by then)
        self.button(EAST, 0), self.button(SELECT, 0)

    def home(self, seconds=0):
        self.button(HOME, 1)
        time.sleep(seconds)
        self.button(HOME, 0)


ULONG, INT = ctypes.c_ulong, ctypes.c_int
X = ctypes.CDLL("libX11.so.6")
X.XOpenDisplay.restype = X.XDefaultRootWindow.restype = X.XCreateSimpleWindow.restype = X.XInternAtom.restype = ULONG
X.XDefaultRootWindow.argtypes = [ULONG]
X.XCreateSimpleWindow.argtypes = [ULONG, ULONG, INT, INT, INT, INT, INT, ULONG, ULONG]
X.XInternAtom.argtypes = [ULONG, ctypes.c_char_p, INT]
X.XMapRaised.argtypes = [ULONG, ULONG]
X.XSetInputFocus.argtypes = [ULONG, ULONG, INT, ULONG]
X.XSync.argtypes = [ULONG, INT]
X.XQueryTree.argtypes = [ULONG, ULONG] + [ctypes.POINTER(ULONG)] * 3 + [ctypes.POINTER(ctypes.c_uint)]
X.XChangeProperty.argtypes = [ULONG, ULONG, ULONG, ULONG, INT, INT, ctypes.POINTER(ULONG), INT]
X.XGetWindowProperty.argtypes = [ULONG, ULONG, ULONG, ctypes.c_long, ctypes.c_long, INT, ULONG] + [ctypes.POINTER(ULONG), ctypes.POINTER(INT)] + [ctypes.POINTER(ULONG)] * 3
display = X.XOpenDisplay(None)
root = X.XDefaultRootWindow(display)


def windows():
    above, over, all, count = ULONG(), ULONG(), ULONG(), ctypes.c_uint()
    X.XQueryTree(display, root, above, over, all, count)
    return {w for w in ctypes.cast(all.value, ctypes.POINTER(ULONG))[:count.value] if named(w)}


def named(window):
    """Whether it is a game's, which has this property"""
    kind, count, left, data, form = ULONG(), ULONG(), ULONG(), ULONG(), INT()
    X.XGetWindowProperty(display, window, X.XInternAtom(display, b"_NET_WM_NAME", 0), 0, 9, 0, 0, kind, form, count, left, data)
    return bool(data.value) and ctypes.string_at(data.value) == b"Stand-in"


def front(copy):
    """This copy's window, or that of another program"""
    window = copy.window if copy else other_window
    X.XMapRaised(display, window)
    X.XSync(display, 0)
    time.sleep(0.2)
    X.XSetInputFocus(display, window, 1, 0)
    # as a window manager tells it
    X.XChangeProperty(display, root, X.XInternAtom(display, b"_NET_ACTIVE_WINDOW", 0), 33, 32, 0, ctypes.byref(ULONG(window)), 1)
    X.XSync(display, 0)
    time.sleep(0.5)


class Copy:
    def __init__(self, name, *options):
        self.name, folder, before = name, f"{work}/{name}", windows()
        os.makedirs(folder)
        env = dict(os.environ, HOME=folder, LINUX_POGUE_DATA=f"{folder}/data", POGUE_OVERLAY_HOME_WITH_STEAM="1", LD_PRELOAD=library)
        with open(f"{folder}/out", "w") as out:
            self.process = subprocess.Popen([program, "launch", game, "--arg", f"{folder}/log", *options], env=env, stdout=out, stderr=out)
        check(until(lambda: windows() - before), f"{name} starts")
        self.window = (windows() - before).pop()
        time.sleep(1.5)
        front(self)

    def quit(self):
        self.process.terminate()
        check(self.process.wait(30) == 0, f"{self.name} ends well")


def opened(): return [copy.name for copy in copies if any(copy.process.pid in pad.kept for pad in (one, two, other))]


def menu(pad, what, expected, press=Pad.chord):
    """Whose menu the controller opens, and closes again"""
    press(pad)
    until(lambda: opened() == expected, 5)
    time.sleep(0.5)
    now = opened()
    check(now == expected, f"{what}: {now}, not {expected}")
    for other_pad in (one, two, other):
        check(other_pad is pad or not expected or other_pad.kept <= {copy.process.pid for copy in copies if copy.name in expected}, f"{what}: a controller is kept by another copy")
    if not now: return
    if press is Pad.home: press(pad)
    else: pad.button(EAST, 1), pad.button(EAST, 0)
    check(until(lambda: not opened(), 5), f"{what}: the menu closes")
    time.sleep(0.5)


other_window = X.XCreateSimpleWindow(display, root, 0, 0, 200, 200, 0, 0, 0)
subprocess.run(["mount", "-t", "tmpfs", "none", "/sys/class/input"], check=True)
one, two, other = Pad(20, "1-1"), Pad(30, "1-2"), Pad(55, "1-3")
ids = [c["id"] for c in json.loads(subprocess.run([program, "controllers"], env=dict(os.environ, LD_PRELOAD=library), capture_output=True, text=True).stdout)]
check(len(ids) == 3 and ids[1] == ids[0] + "#2" and ids[2][:32] != ids[0], f"controllers: {ids}")

copies = []
for name, *options in ("behind",), ("first", "--only-players", "--player", ids[0] + "=1"), ("second", "--only-players", "--player", ids[1] + "=1"), ("last",):
    copies.append(Copy(name, *options))
behind, first, second, last = copies
menu(one, "given to the first", ["first"])
menu(two, "given to the second", ["second"])
front(last)
menu(other, "given to none", ["last"])
front(None)
menu(other, "another program's window in front", [])
menu(one, "given to the first, another program's window in front", ["first"])
front(behind)
menu(other, "the other copy in front", ["behind"])
menu(two, "still the second's", ["second"])
front(behind)
menu(other, "the Xbox button, the other copy in front", ["behind"], Pad.home)
menu(one, "the Xbox button of the first's", ["first"], Pad.home)
front(behind)
menu(other, "the Xbox button held for long", [], lambda pad: pad.home(1))
menu(other, "the Xbox button with another", [], lambda pad: (pad.button(SELECT, 1), pad.home(), pad.button(SELECT, 0)))
one.unplug()
time.sleep(1.5)
menu(two, "the second's while the first's is away", ["second"])
one.plug(21, "1-1")
# (that it was gone has opened the menu)
check(until(lambda: opened() == ["first"], 5), f"the first's is back: {opened()}")
one.button(EAST, 1), one.button(EAST, 0)
check(until(lambda: not opened(), 5), "the first's is back: the menu closes")
time.sleep(1)
menu(one, "the first's, plugged in again", ["first"])
menu(two, "the second's after that", ["second"])
first.quit()
copies.remove(first)
front(behind)
menu(one, "free again", ["behind"])
for copy in copies: copy.quit()
print(passed, failed, flush=True)
os._exit(0)
