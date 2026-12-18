#!/usr/bin/env python3
"""The client side of ipc-clients.sh: `ipc-clients.py PID-OF-RI3 ITS-LOG`."""
import json
import os
import resource
import select
import signal
import socket
import struct
import subprocess
import sys
import threading
import time

RI3, LOG = int(sys.argv[1]), sys.argv[2]
COMMAND, WORKSPACES, SUBSCRIBE, TREE, VERSION, TICK = 0, 1, 2, 4, 7, 10
RI3_AGENT = 0x72690001
failures = 0


def check(what, good, detail=""):
    global failures
    failures += not good
    print(f"{'ok  ' if good else 'FAIL'} {what}{'' if good else f': {detail}'}", flush=True)


class Client:
    def __init__(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(os.environ["I3SOCK"])
        self.sock.settimeout(20)

    def send(self, kind, payload=b""):
        self.sock.sendall(b"i3-ipc" + struct.pack("<II", len(payload), kind) + payload)

    def read(self, size, piece=1 << 20, pause=0.0):
        parts = bytearray()
        while len(parts) < size:
            part = self.sock.recv(min(size - len(parts), piece))
            if not part:
                raise EOFError
            parts += part
            time.sleep(pause)
        return bytes(parts)

    def receive(self, **how):
        size, kind = struct.unpack("<II", self.read(14)[6:])
        return kind, self.read(size, **how)

    def ask(self, kind, payload=b""):
        self.send(kind, payload)
        return self.receive()[1]

    def is_dropped(self, within):
        """Whether ri3 ends the connection. Takes nothing before that."""
        poll = select.poll()
        poll.register(self.sock, 0)
        return any(event & (select.POLLHUP | select.POLLERR) for _, event in poll.poll(within * 1000))


def cpu():
    stat = open(f"/proc/{RI3}/stat").read().rsplit(")", 1)[1].split()
    return (int(stat[11]) + int(stat[12])) / os.sysconf("SC_CLK_TCK")


def ticks(name, count, size):
    """Sends events to everybody who subscribed to ticks, while the caller goes on."""
    def send():
        sender = Client()
        for i in range(count):
            sender.ask(TICK, f"{name}:{i}:".encode() + b"x" * size)
    threading.Thread(target=send, daemon=True).start()


def tick(client, name, **how):
    """The next of the ticks with this name."""
    while True:
        payload = json.loads(client.receive(**how)[1])["payload"]
        if payload.startswith(f"{name}:"):
            return payload.split(":", 2)[1:]


class Probe(threading.Thread):
    """Somebody who asks something all the time: how long does it take at worst?"""

    def __init__(self):
        super().__init__(daemon=True)
        self.worst, self.asked, self.going = 0.0, 0, True

    def run(self):
        client = Client()
        while self.going:
            before = time.monotonic()
            try:
                client.ask(VERSION)
            except OSError:
                self.worst = float("inf")
                return
            self.worst = max(self.worst, time.monotonic() - before)
            self.asked += 1
            time.sleep(0.01)


def stopped_subscriber():
    process = subprocess.Popen(["/src/target/debug/ri3-msg", "-t", "subscribe", "-m", '["tick"]'], stdout=subprocess.DEVNULL)
    time.sleep(0.3)
    process.send_signal(signal.SIGSTOP)
    ticks("stopped", 100, 20000)
    line = ""
    for _ in range(150):
        line = next((line for line in open(LOG) if "disconnected" in line and "ri3-msg" in line), "")
        if line:
            break
        time.sleep(0.1)
    check("a stopped subscriber is disconnected, and the log names it", f"({process.pid})" in line and "took nothing" in line, line)
    process.kill()
    process.wait()


def late_subscriber():
    client = Client()
    client.ask(SUBSCRIBE, b'["tick"]')
    client.receive()
    ticks("late", 100, 20000)
    time.sleep(1)
    numbers = [int(tick(client, "late", piece=30000, pause=0.005)[0]) for _ in range(100)]
    check("a subscriber that reads late and slowly gets every event in order", numbers == list(range(100)), numbers)


def half_request():
    client = Client()
    client.sock.sendall(b"i3-ipc\0\0")
    time.sleep(5)
    client.sock.sendall(b"\0\0" + struct.pack("<I", VERSION))
    check("a request that arrives in two parts is answered", b"human_readable" in client.receive()[1])


def eager():
    client = Client()
    kinds = [TREE, VERSION, WORKSPACES] * 300
    sender = threading.Thread(target=lambda: [client.send(kind) for kind in kinds], daemon=True)
    sender.start()
    time.sleep(1)
    answers = [client.receive()[0] for _ in kinds]
    check("900 requests before the first reply is read are answered in order", answers == kinds)


def never_reads():
    client = Client()
    client.sock.settimeout(0.3)
    try:
        while True:
            client.send(TREE)
    except OSError:
        pass
    before = cpu()
    time.sleep(1)
    used = cpu() - before
    check("a client that only asks is not served until it reads, which costs nothing", used < 0.3, f"{used:.2f} s of CPU in a second")
    check("then it is disconnected", client.is_dropped(10))


def half_closed():
    client = Client()
    for _ in range(200):
        client.send(TREE)
    client.sock.shutdown(socket.SHUT_WR)
    time.sleep(0.5)
    sizes = [len(client.receive()[1]) for _ in range(200)]
    check("a client that is done asking gets all its replies", min(sizes) > 100)


def screenshots():
    client = Client()
    for _ in range(20):
        client.send(RI3_AGENT, b'{"action": "screenshot"}')
    time.sleep(0.5)
    answers = [json.loads(client.receive(piece=5000)[1]) for _ in range(20)]
    check("20 screenshots arrive at a client that reads them slowly", all(a.get("success") for a in answers), str(answers[0])[:200])
    # Outside an agent session, settle is synchronous and waits are rejected so a client cannot queue waits on main ri3.
    settled = json.loads(client.ask(RI3_AGENT, b'{"action": "screenshot", "settle": true}'))
    rejected = json.loads(client.ask(RI3_AGENT, b'{"action": "wait_for_window", "title": "x", "timeout": 1}'))
    check("main ri3 answers settle screenshots synchronously and rejects waits", settled.get("success") and "settled" not in settled and rejected.get("code") == "not_here", (settled.get("success"), "settled" in settled, rejected.get("code")))


def large():
    client = Client()
    client.ask(SUBSCRIBE, b'["tick"]')
    client.receive()
    ticks("large", 1, 5_000_000)
    got = tick(client, "large", piece=100_000)[1]
    check("an event of 5 MB arrives whole", got == "x" * 5_000_000, len(got))
    refused = Client()
    refused.sock.sendall(b"i3-ipc" + struct.pack("<II", 1 << 30, COMMAND) + b"x" * 1000)
    check("a request of 1 GB is refused", refused.is_dropped(2))


def keep_connections():
    """A process that opens 3000 connections once it is told to, and keeps them."""
    (start, go), (ready, done) = os.pipe(), os.pipe()
    child = os.fork()
    if child:
        return child, go, ready
    os.read(start, 1)
    limit = resource.getrlimit(resource.RLIMIT_NOFILE)[1]
    resource.setrlimit(resource.RLIMIT_NOFILE, (min(limit, 8192), limit))
    kept = [Client() for _ in range(3000)]
    os.write(done, b"x")
    time.sleep(60)
    os._exit(len(kept) > 5000)


def crowd(child, go, ready):
    here = Client()
    os.write(go, b"x")
    os.read(ready, 1)
    open_files = len(os.listdir(f"/proc/{RI3}/fd"))
    check("3000 connections of one program do not use up ri3's descriptors", open_files < 500, open_files)
    check("and the connections of others stay", b"4.25" in here.ask(VERSION) and b"4.25" in Client().ask(VERSION))
    os.kill(child, signal.SIGKILL)
    os.waitpid(child, 0)


def visible_workspace():
    return next(w["rect"]["y"] for w in json.loads(Client().ask(WORKSPACES)) if w["visible"])


def wait_for(condition, seconds=15):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if condition():
            return True
        time.sleep(0.1)
    return False


def stopped_bar():
    children = open(f"/proc/{RI3}/task/{RI3}/children").read().split()
    bars = [int(pid) for pid in children if "bar" in open(f"/proc/{pid}/comm").read()]
    if not bars or not wait_for(lambda: visible_workspace() > 0):
        return check("there is a bar", False, children)
    os.kill(bars[0], signal.SIGSTOP)
    client = Client()
    for _ in range(300):
        client.ask(COMMAND, b"workspace 2; workspace 1")
    dropped = wait_for(lambda: any("disconnected" in line and f"({bars[0]})" in line for line in open(LOG)))
    check("a stopped bar is disconnected", dropped)
    os.kill(bars[0], signal.SIGCONT)
    time.sleep(1)
    client.ask(COMMAND, b"bar mode invisible")
    check("it comes back when it goes on: it follows `bar mode`", wait_for(lambda: visible_workspace() == 0), visible_workspace())
    client.ask(COMMAND, b"bar mode dock")
    check("and again", wait_for(lambda: visible_workspace() > 0), visible_workspace())


def attempt(test, *args):
    try:
        test(*args)
    except (OSError, EOFError, ValueError) as err:
        check(test.__name__.replace("_", " "), False, repr(err))


keeper_of_connections = keep_connections()
probe = Probe()
probe.start()
tests = [screenshots, stopped_subscriber, late_subscriber, half_request, eager, half_closed, large, stopped_bar]
threads = [threading.Thread(target=attempt, args=[test]) for test in tests]
for thread in threads:
    thread.start()
for thread in threads:
    thread.join()
attempt(crowd, *keeper_of_connections)
attempt(never_reads)
probe.going = False
probe.join(5)
check("meanwhile everybody else got answers at once", probe.worst < 2 and probe.asked > 50, f"{probe.asked} answers, the slowest after {probe.worst:.2f} s")
print(f"     ({probe.asked} answers, the slowest after {probe.worst * 1000:.0f} ms)", file=sys.stderr)
before = cpu()
time.sleep(1)
used = cpu() - before
check("ri3 is idle afterwards", used < 0.1, f"{used:.2f} s of CPU in a second")
print(f"== {failures} failures")
