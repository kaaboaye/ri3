#!/usr/bin/env python3
"""An X11 window that asks the window manager for something before it is mapped, through libX11 (no toolkit does
exactly that on request). Prints its id and stays until killed:

    x11_window.py TITLE [--geometry WxH+X+Y] [--state NAME…] [--desktop N]
    x11_window.py --frame-extents     asks for _NET_REQUEST_FRAME_EXTENTS and prints the answer
    x11_window.py --send TYPE WINDOW DATA…   sends a client message to the window manager, e.g. _NET_ACTIVE_WINDOW
    x11_window.py --sync              waits until the window manager handled what came before (i3's I3_SYNC)

--state takes _NET_WM_STATE atoms without their prefix (FULLSCREEN, STICKY, MODAL).
"""
import argparse
import ctypes
import re
import sys
import time

x = ctypes.cdll.LoadLibrary("libX11.so.6")
ulong = ctypes.c_ulong
x.XOpenDisplay.restype = ctypes.c_void_p
x.XDefaultRootWindow.restype = ulong
x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
x.XInternAtom.restype = ulong
x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
x.XCreateSimpleWindow.restype = ulong
x.XCreateSimpleWindow.argtypes = [ctypes.c_void_p, ulong, ctypes.c_int, ctypes.c_int, ctypes.c_uint, ctypes.c_uint,
                                  ctypes.c_uint, ulong, ulong]
x.XChangeProperty.argtypes = [ctypes.c_void_p, ulong, ulong, ulong, ctypes.c_int, ctypes.c_int, ctypes.c_void_p,
                              ctypes.c_int]
x.XStoreName.argtypes = [ctypes.c_void_p, ulong, ctypes.c_char_p]
x.XMapWindow.argtypes = [ctypes.c_void_p, ulong]
x.XFlush.argtypes = [ctypes.c_void_p]
x.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
x.XGetWindowProperty.argtypes = [ctypes.c_void_p, ulong, ulong, ctypes.c_long, ctypes.c_long, ctypes.c_int, ulong,
                                 ctypes.POINTER(ulong), ctypes.POINTER(ctypes.c_int), ctypes.POINTER(ulong),
                                 ctypes.POINTER(ulong), ctypes.POINTER(ctypes.c_void_p)]
x.XSendEvent.argtypes = [ctypes.c_void_p, ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
x.XPending.argtypes = [ctypes.c_void_p]
x.XNextEvent.argtypes = [ctypes.c_void_p, ctypes.c_void_p]

XA_ATOM, XA_CARDINAL = 4, 6
SUBSTRUCTURE_NOTIFY, SUBSTRUCTURE_REDIRECT = 1 << 19, 1 << 20


class ClientMessage(ctypes.Structure):
    _fields_ = [("type", ctypes.c_int), ("serial", ulong), ("send_event", ctypes.c_int), ("display", ctypes.c_void_p),
                ("window", ulong), ("message_type", ulong), ("format", ctypes.c_int), ("data", ctypes.c_long * 5)]


class Event(ctypes.Union):
    _fields_ = [("client", ClientMessage), ("pad", ctypes.c_long * 24)]


def atom(display, name):
    return x.XInternAtom(display, name.encode(), 0)


def set_longs(display, window, name, kind, values):
    data = (ctypes.c_long * len(values))(*values)
    x.XChangeProperty(display, window, atom(display, name), kind, 32, 0, data, len(values))


def cardinals(display, window, name):
    kind, fmt, count, after, data = ulong(), ctypes.c_int(), ulong(), ulong(), ctypes.c_void_p()
    x.XGetWindowProperty(display, window, atom(display, name), 0, 16, 0, XA_CARDINAL, ctypes.byref(kind),
                         ctypes.byref(fmt), ctypes.byref(count), ctypes.byref(after), ctypes.byref(data))
    if not data.value:
        return None
    return list(ctypes.cast(data, ctypes.POINTER(ctypes.c_long))[:count.value])


def send(display, root, kind, window, data):
    event = Event()
    event.client.type, event.client.window, event.client.format = 33, window, 32
    event.client.message_type = atom(display, kind)
    for i, value in enumerate(data[:5]):
        event.client.data[i] = value
    x.XSendEvent(display, root, 0, SUBSTRUCTURE_NOTIFY | SUBSTRUCTURE_REDIRECT, ctypes.byref(event))
    x.XSync(display, 0)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("title", nargs="?", default="x11-window")
    parser.add_argument("--geometry", default="300x200+0+0")
    parser.add_argument("--state", nargs="*", default=[])
    parser.add_argument("--desktop", type=lambda v: int(v) & 0xFFFFFFFF)
    parser.add_argument("--frame-extents", action="store_true")
    parser.add_argument("--send", nargs="+", metavar="TYPE WINDOW DATA")
    parser.add_argument("--sync", action="store_true")
    options = parser.parse_args()
    display = x.XOpenDisplay(None)
    if not display:
        sys.exit("cannot open the display")
    root = x.XDefaultRootWindow(display)
    if options.sync:
        window = x.XCreateSimpleWindow(display, root, 0, 0, 1, 1, 0, 0, 0)
        random = int(time.time() * 1000) & 0x7FFFFFFF
        send(display, root, "I3_SYNC", window, [window, random])
        event = Event()
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            while x.XPending(display):
                x.XNextEvent(display, ctypes.byref(event))
                if event.client.type == 33 and event.client.data[1] == random:
                    print("synced")
                    return
            time.sleep(0.01)
        print("no answer")
        return
    if options.send:
        send(display, root, options.send[0], int(options.send[1], 0), [int(v, 0) for v in options.send[2:]])
        return
    w, h, left, top = map(int, re.fullmatch(r"(\d+)x(\d+)\+(-?\d+)\+(-?\d+)", options.geometry).groups())
    window = x.XCreateSimpleWindow(display, root, left, top, w, h, 0, 0, 0x336699)
    x.XStoreName(display, window, options.title.encode())
    if options.frame_extents:
        send(display, root, "_NET_REQUEST_FRAME_EXTENTS", window, [])
        for _ in range(50):
            x.XSync(display, 0)
            extents = cardinals(display, window, "_NET_FRAME_EXTENTS")
            if extents:
                print(" ".join(map(str, extents)))
                return
            time.sleep(0.1)
        print("none")
        return
    states = [atom(display, f"_NET_WM_STATE_{s}") for s in options.state]
    if states:
        set_longs(display, window, "_NET_WM_STATE", XA_ATOM, states)
    if options.desktop is not None:
        set_longs(display, window, "_NET_WM_DESKTOP", XA_CARDINAL, [options.desktop])
    # Where the window manager may not move it: USPosition and USSize in WM_NORMAL_HINTS.
    hints = [1 | 2, left, top, w, h] + [0] * 13
    set_longs(display, window, "WM_NORMAL_HINTS", atom(display, "WM_SIZE_HINTS"), hints)
    x.XMapWindow(display, window)
    x.XFlush(display)
    print(window, flush=True)
    while True:
        time.sleep(3600)


main()
