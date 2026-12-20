#!/usr/bin/env python3
"""Probe host Wayland globals after a chosen number of live ancestor processes."""

import os
import subprocess
import sys

socket, depth, output = sys.argv[1], int(sys.argv[2]), sys.argv[3]
for _ in range(depth):
    pid = os.fork()
    if pid:
        _, status = os.waitpid(pid, 0)
        sys.exit(os.waitstatus_to_exitcode(status))

env = dict(os.environ, WAYLAND_DISPLAY=socket)
result = subprocess.run(["wayland-info"], env=env, capture_output=True, text=True, timeout=10)
with open(output, "w", encoding="utf-8") as file:
    file.write(result.stdout)
    file.write(result.stderr)
sys.exit(result.returncode)
