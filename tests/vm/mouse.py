#!/usr/bin/env python3
"""A relative mouse made of nothing (uinput), for pointer motion tests in the guest. Runs as root:

    mouse.py warp X Y W H                    move an absolute pointer to (X, Y) on a WxH screen
    mouse.py circle HZ SECONDS RADIUS RPS    move in a circle at HZ events/s
    mouse.py cross HZ SECONDS RADIUS RPS     sweep horizontally across a boundary at HZ events/s
"""
import math
import sys
import time

import libevdev
from libevdev import EV_ABS, EV_KEY, EV_REL, EV_SYN, InputAbsInfo, InputEvent


def warp(x, y, width, height):
    device = libevdev.Device()
    device.name = "ri3 test warp"
    device.enable(EV_KEY.BTN_LEFT)
    device.enable(EV_ABS.ABS_X, InputAbsInfo(minimum=0, maximum=width))
    device.enable(EV_ABS.ABS_Y, InputAbsInfo(minimum=0, maximum=height))
    uinput = device.create_uinput_device()
    time.sleep(0.2)
    uinput.send_events([
        InputEvent(EV_ABS.ABS_X, x),
        InputEvent(EV_ABS.ABS_Y, y),
        InputEvent(EV_SYN.SYN_REPORT, 0),
    ])
    time.sleep(0.2)


def move(mode, hz, seconds, radius, rps):
    device = libevdev.Device()
    device.name = "ri3 test mouse"
    device.enable(EV_REL.REL_X)
    device.enable(EV_REL.REL_Y)
    device.enable(EV_KEY.BTN_LEFT)
    device.enable(EV_KEY.BTN_RIGHT)
    device.enable(EV_KEY.BTN_MIDDLE)
    uinput = device.create_uinput_device()
    time.sleep(0.5)

    period = 1.0 / hz
    steps = int(seconds * hz)
    started = time.monotonic()
    prev_x = 0.0
    prev_y = -radius * 0.5 if mode == "circle" else 0.0
    acc_x = 0.0
    acc_y = 0.0
    for i in range(1, steps + 1):
        target = started + i * period
        angle = 2.0 * math.pi * rps * (i * period)
        if mode == "circle":
            x = radius * math.sin(angle)
            y = radius * (1.0 - math.cos(angle)) - radius * 0.5
        else:
            x = radius * math.sin(angle)
            y = (radius * 0.2) * math.sin(2.0 * angle)
        dx_f = (x - prev_x) + acc_x
        dy_f = (y - prev_y) + acc_y
        dx, dy = int(round(dx_f)), int(round(dy_f))
        acc_x, acc_y = dx_f - dx, dy_f - dy
        prev_x, prev_y = x, y

        now = time.monotonic()
        if target - now > 0.0002:
            time.sleep(target - now - 0.0001)
        while time.monotonic() < target:
            pass
        events = []
        if dx:
            events.append(InputEvent(EV_REL.REL_X, dx))
        if dy:
            events.append(InputEvent(EV_REL.REL_Y, dy))
        if events:
            events.append(InputEvent(EV_SYN.SYN_REPORT, 0))
            uinput.send_events(events)


if __name__ == "__main__":
    action = sys.argv[1]
    if action == "warp":
        warp(*map(int, sys.argv[2:6]))
    elif action in ("circle", "cross"):
        move(action, int(sys.argv[2]), float(sys.argv[3]), float(sys.argv[4]), float(sys.argv[5]))
    else:
        sys.exit(f"unknown action: {action}")
