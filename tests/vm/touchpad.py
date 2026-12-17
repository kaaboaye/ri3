#!/usr/bin/env python3
"""A touchpad made of nothing (uinput), for gestures in the guest. Runs as root:

    touchpad.py swipe FINGERS     fingers come down, move to the right together and lift
    touchpad.py pinch             two fingers move apart
    touchpad.py hold FINGERS      fingers rest a moment and lift

The device appears, does that, and goes away; libinput needs a moment to take it in, which is waited for.
"""
import sys
import time

import libevdev
from libevdev import InputAbsInfo, InputEvent
from libevdev import EV_ABS, EV_KEY, EV_SYN, INPUT_PROP_BUTTONPAD, INPUT_PROP_POINTER

WIDTH, HEIGHT, RESOLUTION = 1200, 800, 12  # 100 x 66 mm
SLOTS = 5
TOOLS = {1: EV_KEY.BTN_TOOL_FINGER, 2: EV_KEY.BTN_TOOL_DOUBLETAP, 3: EV_KEY.BTN_TOOL_TRIPLETAP,
         4: EV_KEY.BTN_TOOL_QUADTAP, 5: EV_KEY.BTN_TOOL_QUINTTAP}

device = libevdev.Device()
device.name = "ri3 test touchpad"
device.enable(INPUT_PROP_POINTER)
device.enable(INPUT_PROP_BUTTONPAD)
for key in [EV_KEY.BTN_LEFT, EV_KEY.BTN_TOUCH, *TOOLS.values()]:
    device.enable(key)
axis = lambda maximum: InputAbsInfo(minimum=0, maximum=maximum, resolution=RESOLUTION)
device.enable(EV_ABS.ABS_X, axis(WIDTH))
device.enable(EV_ABS.ABS_Y, axis(HEIGHT))
device.enable(EV_ABS.ABS_MT_SLOT, InputAbsInfo(minimum=0, maximum=SLOTS - 1))
device.enable(EV_ABS.ABS_MT_TRACKING_ID, InputAbsInfo(minimum=0, maximum=65535))
device.enable(EV_ABS.ABS_MT_POSITION_X, axis(WIDTH))
device.enable(EV_ABS.ABS_MT_POSITION_Y, axis(HEIGHT))
uinput = device.create_uinput_device()
time.sleep(1.5)

tracking = 100


def frame(fingers, down=None):
    """All fingers at their places ([(x, y)] or None for lifted), one SYN_REPORT."""
    global tracking
    events = []
    for slot, place in enumerate(fingers):
        events.append(InputEvent(EV_ABS.ABS_MT_SLOT, slot))
        if place is None:
            events.append(InputEvent(EV_ABS.ABS_MT_TRACKING_ID, -1))
            continue
        if down:
            tracking += 1
            events.append(InputEvent(EV_ABS.ABS_MT_TRACKING_ID, tracking))
        events += [InputEvent(EV_ABS.ABS_MT_POSITION_X, int(place[0])), InputEvent(EV_ABS.ABS_MT_POSITION_Y, int(place[1]))]
    touching = [p for p in fingers if p is not None]
    if touching:
        events += [InputEvent(EV_ABS.ABS_X, int(touching[0][0])), InputEvent(EV_ABS.ABS_Y, int(touching[0][1]))]
    if down is not None:
        events.append(InputEvent(EV_KEY.BTN_TOUCH, 1 if down else 0))
        events.append(InputEvent(TOOLS[len(fingers)], 1 if down else 0))
    events.append(InputEvent(EV_SYN.SYN_REPORT, 0))
    uinput.send_events(events)
    time.sleep(0.012)


def gesture(start, step, steps):
    places = list(start)
    frame(places, down=True)
    for _ in range(steps):
        places = [(x + dx, y + dy) for (x, y), (dx, dy) in zip(places, step)]
        frame(places)
    frame([None] * len(places), down=False)


kind = sys.argv[1]
if kind == "swipe":
    n = int(sys.argv[2])
    gesture([(300 + 120 * i, 400) for i in range(n)], [(12, 0)] * n, 40)
elif kind == "pinch":
    gesture([(500, 400), (700, 400)], [(-6, -3), (6, 3)], 40)
elif kind == "hold":
    n = int(sys.argv[2])
    places = [(400 + 120 * i, 400) for i in range(n)]
    frame(places, down=True)
    for _ in range(60):
        frame(places)
    frame([None] * n, down=False)
time.sleep(0.5)
