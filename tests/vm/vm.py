#!/usr/bin/env python3
"""The virtual machine ri3's hardware backend is tested in: QEMU with a virtio GPU (drawn by the host's GPU through
virgl), a keyboard and a mouse. Runs inside the ri3-vm container, see README.md.

As a program it controls a VM that stays up, to look around by hand (from outside: tests/vm/run.sh vm ...):

    vm.py start                   boot and keep running
    vm.py sh [-r] COMMAND         run a command in the guest as the user (-r: root) and print its output
    vm.py key ctrl-alt-f2 ...     press key combinations (QEMU's key names)
    vm.py type TEXT               type on the keyboard (US layout)
    vm.py move DX DY | click [left|middle|right]
    vm.py monitor 0|1 WxH|off     plug a monitor in, change it or unplug it
    vm.py shot FILE [0|1]         what a monitor shows, as a PNG
"""
import collections
import json
import os
import select
import socket
import struct
import subprocess
import sys
import time
import zlib

DIR = "/tmp/vm"
KEYS = {" ": "spc", "\n": "ret", "-": "minus", "=": "equal", "/": "slash", ".": "dot", ",": "comma", ";": "semicolon",
        "'": "apostrophe", "`": "grave_accent", "\\": "backslash", "[": "bracket_left", "]": "bracket_right"}
SHIFTED = {"_": "-", "+": "=", "?": "/", ">": ".", "<": ",", ":": ";", '"': "'", "~": "`", "|": "\\", "{": "[",
           "}": "]", **dict(zip("!@#$%^&*()", "1234567890"))}


# A sound card, and a USB controller to plug another one into (scenarios.py, `sound`).
SOUND = ["-audiodev", "none,id=none", "-device", "intel-hda", "-device", "hda-output,audiodev=none", "-device", "qemu-xhci,id=usb"]


def connect(name, timeout=10):
    """A connection to one of QEMU's sockets, once it exists."""
    deadline = time.monotonic() + timeout
    while True:
        sock = socket.socket(socket.AF_UNIX)
        try:
            sock.connect(f"{DIR}/{name}")
            return sock
        except OSError:
            sock.close()
            if time.monotonic() > deadline:
                raise
            time.sleep(0.02)


class Lines:
    """JSON lines over a socket."""

    def __init__(self, sock):
        self.sock, self.buffer = sock, b""

    def send(self, message):
        self.sock.sendall(json.dumps(message).encode() + b"\n")

    def receive(self, timeout):
        self.sock.settimeout(timeout)
        while b"\n" not in self.buffer:
            data = self.sock.recv(65536)
            if not data:
                raise ConnectionError("the VM is gone")
            self.buffer += data
        line, self.buffer = self.buffer.split(b"\n", 1)
        return json.loads(line)


class Image:
    """A picture: rows of 32-bit BGRX pixels."""

    def __init__(self, width, height, pixels):
        self.width, self.height, self.pixels = width, height, pixels

    def pixel(self, x, y):
        blue, green, red = self.pixels[(y * self.width + x) * 4 :][:3]
        return f"{red:02x}{green:02x}{blue:02x}"

    def colors(self):
        """Colors with their share of the picture in percent, the most common first."""
        counts = collections.Counter(memoryview(self.pixels).cast("I")[::7])  # every 7th pixel is plenty
        total = sum(counts.values())
        return [(f"{color & 0xffffff:06x}", 100 * n / total) for color, n in counts.most_common()]

    def share(self, color):
        return dict(self.colors()).get(color, 0)

    def is_black(self):
        return self.share("000000") > 99.9

    def __str__(self):
        colors = ", ".join(f"{color}:{share:.1f}%" for color, share in self.colors()[:4])
        return f"{self.width}x{self.height} {colors}"

    def save(self, path):
        """Writes a PNG."""
        def chunk(kind, body):
            return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

        rgb = bytearray(self.width * self.height * 3)
        for channel in range(3):
            rgb[channel::3] = self.pixels[2 - channel :: 4]
        stride = self.width * 3
        rows = b"".join(b"\0" + rgb[y * stride : (y + 1) * stride] for y in range(self.height))
        header = struct.pack(">IIBBBBB", self.width, self.height, 8, 2, 0, 0, 0)
        with open(path, "wb") as file:
            file.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(rows, 1)) + chunk(b"IEND", b""))


class Monitor:
    """A monitor of the virtual GPU, seen through its VNC server. That is the only place where QEMU shows pictures
    that stay on the GPU (its `screendump` cannot) and the hardware cursor, and where a monitor can be resized or
    unplugged."""

    def __init__(self, head):
        self.head = head
        self.connect()

    def connect(self):
        self.sock = connect(f"vnc{self.head}")
        self.sock.settimeout(5)
        self.buffer = b""
        # The hardware cursor: (width, height, hotspot, number of visible pixels).
        self.cursor = None
        self.read(12)
        self.sock.sendall(b"RFB 003.008\n")
        self.read(self.read(1)[0])
        self.sock.sendall(b"\x01")  # no authentication
        assert self.read(4) == b"\0\0\0\0"
        self.sock.sendall(b"\x01")  # shared
        self.resize(*struct.unpack(">HH", self.read(4)))
        assert self.read(16)[:13] == bytes((32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0)), "BGRX pixels"
        self.read(struct.unpack(">I", self.read(4))[0])
        encodings = [0, -223, -239, -308]  # raw, desktop size, cursor, extended desktop size
        self.sock.sendall(struct.pack(f">BxH{len(encodings)}i", 2, len(encodings), *encodings))

    def read(self, count):
        while len(self.buffer) < count:
            data = self.sock.recv(1 << 20)
            if not data:
                raise ConnectionError("VNC closed")
            self.buffer += data
        data, self.buffer = self.buffer[:count], self.buffer[count:]
        return data

    def resize(self, width, height):
        self.width, self.height = width, height
        self.pixels = bytearray(width * height * 4)

    def plug(self, width, height):
        """Connects a monitor with this preferred size, or unplugs it (0x0)."""
        message = struct.pack(">BxHHBxIHHHHI", 251, width, height, 1, 0, 0, 0, width, height, 0)
        self.again(lambda: self.sock.sendall(message))

    def again(self, action):
        """QEMU drops a viewer now and then. Does `action` over a new connection then."""
        try:
            return action()
        except (ConnectionError, BrokenPipeError):
            self.connect()
            return action()

    def shot(self):
        """What the monitor shows now (the hardware cursor is kept apart, in `cursor`)."""
        return self.again(self.take_shot)

    def take_shot(self):
        while True:
            # A request for everything is answered at the next refresh; a size change comes first, alone.
            self.sock.sendall(struct.pack(">BBHHHH", 3, 0, 0, 0, self.width, self.height))
            covered = 0
            while covered < self.width * self.height:
                if not self.buffer and not select.select([self.sock], [], [], 1)[0]:
                    break  # QEMU forgets a request when the monitor changes at the same time.
                size = (self.width, self.height)
                covered += self.update()
                if size != (self.width, self.height):
                    break
            else:
                return Image(self.width, self.height, bytes(self.pixels))

    def update(self):
        """Takes in one update; returns how many pixels it had."""
        kind = self.read(1)[0]
        assert kind == 0, f"unexpected VNC message {kind}"
        pixels = 0
        for _ in range(struct.unpack(">xH", self.read(3))[0]):
            x, y, width, height, encoding = struct.unpack(">HHHHi", self.read(12))
            if encoding == 0:
                data, pixels = self.read(width * height * 4), pixels + width * height
                for row in range(height):
                    start = ((y + row) * self.width + x) * 4
                    self.pixels[start : start + width * 4] = data[row * width * 4 : (row + 1) * width * 4]
            elif encoding == -223:
                self.resize(width, height)
            elif encoding == -239:
                self.read(width * height * 4)
                mask = self.read((width + 7) // 8 * height)
                self.cursor = (width, height, (x, y), sum(byte.bit_count() for byte in mask))
            elif encoding == -308:
                screens = self.read(4)[0]
                self.read(16 * screens)
                self.resize(width, height)
            else:
                raise AssertionError(f"unexpected VNC encoding {encoding}")
        return pixels


class Vm:
    def __init__(self):
        self.qmp = Lines(connect("qmp"))
        self.qmp.receive(10)
        self.command("qmp_capabilities")
        self.agent = Lines(connect("agent"))
        self.monitors = [Monitor(0), Monitor(1)]

    @staticmethod
    def start(gpu="virtio-gpu-gl-pci", extra=(), nice=10):
        """Boots a VM. Its sockets and logs are in /tmp/vm. `nice`: QEMU's niceness; benchmarks want 0, so that the
        host's other work takes less of the guest's processors away."""
        os.makedirs(DIR, exist_ok=True)
        share = "local,readonly=on,security_model=none,multidevs=remap"
        display = ["-display", "egl-headless,rendernode=/dev/dri/renderD128"] if "-gl" in gpu else ["-display", "none"]
        return subprocess.Popen(
            ["nice", "-n", str(nice), "qemu-system-x86_64", "-nodefaults", "-no-user-config",
             "-machine", "q35,i8042=off", "-accel", "kvm", "-cpu", "host", "-smp", "4", "-m", "3G",
             "-kernel", "/vm/vmlinuz", "-initrd", "/vm/initramfs",
             # No boot messages on the consoles, the tests look at them.
             "-append", "quiet console=ttyS0 systemd.show_status=no",
             "-serial", f"file:{DIR}/serial.log",
             "-fsdev", f"{share},id=rootfs,path=/", "-device", "virtio-9p-pci,fsdev=rootfs,mount_tag=rootfs",
             "-fsdev", f"{share},id=src,path=/src", "-device", "virtio-9p-pci,fsdev=src,mount_tag=src",
             "-device", "virtio-serial-pci",
             "-chardev", f"socket,id=agent,path={DIR}/agent,server=on,wait=off",
             "-device", "virtserialport,chardev=agent,name=vm-agent",
             "-device", f"{gpu},id=gpu,max_outputs=2,xres=1280,yres=800", *display,
             "-vnc", f"unix:{DIR}/vnc0,id=head0,display=gpu,head=0",
             "-vnc", f"unix:{DIR}/vnc1,id=head1,display=gpu,head=1",
             "-device", "virtio-keyboard-pci", "-device", "virtio-mouse-pci",
             "-qmp", f"unix:{DIR}/qmp,server=on,wait=off", *extra],
            stdin=subprocess.DEVNULL, stdout=open(f"{DIR}/qemu.log", "w"), stderr=subprocess.STDOUT)

    def command(self, name, **arguments):
        self.qmp.send({"execute": name, "arguments": arguments})
        while True:
            answer = self.qmp.receive(20)
            if "error" in answer:
                raise RuntimeError(f"{name}: {answer['error']['desc']}")
            if "return" in answer:
                return answer["return"]

    def sh(self, command, root=False, timeout=20):
        """Runs a shell command in the guest; returns its exit code and output."""
        self.agent.send({"user": "root" if root else "dev", "command": command, "timeout": timeout})
        answer = self.agent.receive(timeout + 60)
        return answer["code"], answer["output"]

    def wait_boot(self):
        self.sh("systemctl is-system-running --wait", root=True, timeout=60)

    def press(self, key, down):
        """Presses a key and keeps it down, or lets go of it."""
        self.command("input-send-event", events=[{"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": key}}}])

    def key(self, combination):
        """Presses keys together, like `ctrl-alt-f2`."""
        names = {"mod": "meta_l", "super": "meta_l"}
        keys = [{"type": "qcode", "data": names.get(k, k)} for k in combination.split("-")]
        for down, order in ((True, keys), (False, keys[::-1])):
            for key in order:
                self.command("input-send-event", events=[{"type": "key", "data": {"down": down, "key": key}}])
        # The guest's kernel keeps some 16 key presses for a program that is busy, and drops all of them when there are more.
        time.sleep(0.004)

    def type(self, text):
        for char in text:
            shift = char in SHIFTED or char.isupper()
            char = SHIFTED.get(char, char).lower()
            self.key(("shift-" if shift else "") + KEYS.get(char, char))

    def move(self, dx, dy):
        self.command("input-send-event", events=[{"type": "rel", "data": {"axis": axis, "value": value}}
                                                 for axis, value in (("x", dx), ("y", dy))])

    def button(self, button, down):
        self.command("input-send-event", events=[{"type": "btn", "data": {"down": down, "button": button}}])

    def click(self, button="left"):
        self.button(button, True)
        time.sleep(0.03)
        self.button(button, False)

    def shot(self, head=0, path=None):
        """What a monitor shows (without a hardware cursor); also saved as a PNG if `path` is given."""
        image = self.monitors[head].shot()
        if path:
            image.save(path)
        return image


def main():
    command, args = sys.argv[1] if len(sys.argv) > 1 else "", sys.argv[2:]
    if command == "start":
        qemu = Vm.start(extra=SOUND)
        try:
            started = time.monotonic()
            Vm().wait_boot()
            print(f"booted in {time.monotonic() - started:.1f} s", flush=True)
            qemu.wait()
        except (Exception, KeyboardInterrupt):
            print(open(f"{DIR}/qemu.log").read() + open(f"{DIR}/serial.log").read())
            qemu.terminate()
            raise
        return
    vm = Vm()
    if command == "sh":
        root = args[0] == "-r"
        code, output = vm.sh(" ".join(args[root:]), root=root, timeout=120)
        sys.stdout.write(output)
        sys.exit(code)
    elif command == "key":
        for combination in args:
            vm.key(combination)
    elif command == "type":
        vm.type(" ".join(args).replace("\\n", "\n"))
    elif command == "move":
        vm.move(int(args[0]), int(args[1]))
    elif command == "click":
        vm.click(*args)
    elif command == "monitor":
        size = (0, 0) if args[1] == "off" else map(int, args[1].split("x"))
        vm.monitors[int(args[0])].plug(*size)
        time.sleep(0.2)
    elif command == "shot":
        image = vm.shot(int(args[1]) if len(args) > 1 else 0, args[0])
        print(image, "cursor:", vm.monitors[0].cursor)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
