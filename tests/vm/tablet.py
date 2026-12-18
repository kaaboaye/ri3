#!/usr/bin/env python3
"""A drawing tablet made of nothing (uinput), for tablet-v2 tests in the guest. Runs as root:

    tablet.py stroke    pen enters proximity, presses down with pressure and tilt, moves, clicks stylus button, lifts, leaves

The device appears, does that, and goes away; libinput needs a moment to take it in, which is waited for.
"""
import sys
import time

import libevdev
from libevdev import EV_ABS, EV_KEY, EV_SYN, InputAbsInfo, InputEvent

WIDTH, HEIGHT, RESOLUTION = 20000, 12000, 100

device = libevdev.Device()
device.name = "ri3 test tablet"
for key in [EV_KEY.BTN_TOOL_PEN, EV_KEY.BTN_TOUCH, EV_KEY.BTN_STYLUS, EV_KEY.BTN_STYLUS2]:
    device.enable(key)
device.enable(EV_ABS.ABS_X, InputAbsInfo(minimum=0, maximum=WIDTH, resolution=RESOLUTION))
device.enable(EV_ABS.ABS_Y, InputAbsInfo(minimum=0, maximum=HEIGHT, resolution=RESOLUTION))
device.enable(EV_ABS.ABS_PRESSURE, InputAbsInfo(minimum=0, maximum=4096))
device.enable(EV_ABS.ABS_DISTANCE, InputAbsInfo(minimum=0, maximum=63))
device.enable(EV_ABS.ABS_TILT_X, InputAbsInfo(minimum=-60, maximum=60, resolution=1))
device.enable(EV_ABS.ABS_TILT_Y, InputAbsInfo(minimum=-60, maximum=60, resolution=1))
uinput = device.create_uinput_device()
time.sleep(1.5)


def send(events):
    uinput.send_events([*events, InputEvent(EV_SYN.SYN_REPORT, 0)])
    time.sleep(0.02)


mode = sys.argv[1] if len(sys.argv) > 1 else "stroke"
if mode == "stroke":
    # Proximity in at center of tablet.
    send([
        InputEvent(EV_KEY.BTN_TOOL_PEN, 1),
        InputEvent(EV_ABS.ABS_X, 10000),
        InputEvent(EV_ABS.ABS_Y, 6000),
        InputEvent(EV_ABS.ABS_DISTANCE, 10),
        InputEvent(EV_ABS.ABS_TILT_X, 15),
        InputEvent(EV_ABS.ABS_TILT_Y, -20),
    ])
    # Tip down with pressure and drag across the canvas.
    send([
        InputEvent(EV_ABS.ABS_DISTANCE, 0),
        InputEvent(EV_KEY.BTN_TOUCH, 1),
        InputEvent(EV_ABS.ABS_PRESSURE, 2048),
        InputEvent(EV_ABS.ABS_X, 11000),
        InputEvent(EV_ABS.ABS_Y, 6500),
        InputEvent(EV_ABS.ABS_TILT_X, 25),
        InputEvent(EV_ABS.ABS_TILT_Y, -10),
    ])
    send([
        InputEvent(EV_ABS.ABS_PRESSURE, 3072),
        InputEvent(EV_ABS.ABS_X, 12000),
        InputEvent(EV_ABS.ABS_Y, 7000),
    ])
    # Stylus barrel button press and release.
    send([InputEvent(EV_KEY.BTN_STYLUS, 1)])
    send([InputEvent(EV_KEY.BTN_STYLUS, 0)])
    # Tip up and proximity out.
    send([
        InputEvent(EV_KEY.BTN_TOUCH, 0),
        InputEvent(EV_ABS.ABS_PRESSURE, 0),
        InputEvent(EV_ABS.ABS_DISTANCE, 15),
    ])
    send([
        InputEvent(EV_KEY.BTN_TOOL_PEN, 0),
        InputEvent(EV_ABS.ABS_DISTANCE, 0),
    ])
time.sleep(0.5)
