#!/usr/bin/env python3
"""What the kernel does to the monitors, from its function tracer. Runs in the guest as root:

    kms_trace.py start      forget everything so far and record
    kms_trace.py stop       print what happened since, as JSON: [[seconds (wall clock), process, function], …]

Unlike a look at /sys/kernel/debug/dri/*/state now and then, this cannot miss a monitor that was off for a moment.
"""
import json
import re
import sys
import time

TRACING = "/sys/kernel/tracing"
FUNCTIONS = [
    "virtio_gpu_crtc_atomic_disable",  # the monitor goes dark
    "virtio_gpu_crtc_mode_set_nofb",  # it gets a mode
    "virtio_gpu_crtc_atomic_enable",  # and is lit
    "virtio_gpu_primary_plane_update",  # a frame
    "drm_framebuffer_remove",  # a framebuffer goes away, along with whatever shows it
    "drm_fb_helper_set_par",  # the console takes the monitors
    "drm_open", "drm_release",
]


def write(name, text):
    with open(f"{TRACING}/{name}", "w") as file:
        file.write(text)


def main():
    if sys.argv[1] == "start":
        write("tracing_on", "0")
        write("trace_clock", "mono")
        write("set_ftrace_filter", "\n".join(FUNCTIONS))
        write("current_tracer", "function")
        write("trace", "")
        write("tracing_on", "1")
        return
    write("tracing_on", "0")
    to_wall_clock = time.time() - time.monotonic()
    events = []
    with open(f"{TRACING}/trace") as file:
        for line in file:
            if match := re.match(r"\s*(.+)-\d+\s+\[\d+\]\s+\S+\s+([\d.]+): (\w+)", line):
                process, at, function = match.groups()
                events.append((float(at) + to_wall_clock, process, function))
    write("current_tracer", "nop")
    print(json.dumps(events))


main()
