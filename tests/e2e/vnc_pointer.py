#!/usr/bin/env python3
"""A VNC viewer that only moves and clicks (RFB 3.8 without a password), for wayvnc.

    vnc_pointer.py PORT ACTION…    ACTION: `move X Y` or `click X Y`; prints the screen size and `done`
"""
import socket
import struct
import sys
import time


def read(s, n):
    data = b""
    while len(data) < n:
        chunk = s.recv(n - len(data))
        if not chunk:
            sys.exit("the server hung up")
        data += chunk
    return data


s = socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=10)
read(s, 12)
s.sendall(b"RFB 003.008\n")
types = read(s, read(s, 1)[0])
if 1 not in types:
    sys.exit(f"no way in without a password: {list(types)}")
s.sendall(bytes([1]))
if struct.unpack(">I", read(s, 4))[0] != 0:
    sys.exit("refused")
s.sendall(bytes([1]))  # shared
width, height = struct.unpack(">HH", read(s, 4))
read(s, 16)
read(s, struct.unpack(">I", read(s, 4))[0])
print(f"screen {width}x{height}", flush=True)
args = sys.argv[2:]
while args:
    action, x, y, args = args[0], int(args[1]), int(args[2]), args[3:]
    s.sendall(struct.pack(">BBHH", 5, 0, x, y))
    if action == "click":
        s.sendall(struct.pack(">BBHH", 5, 1, x, y))
        time.sleep(0.05)
        s.sendall(struct.pack(">BBHH", 5, 0, x, y))
    time.sleep(0.3)
print("done", flush=True)
