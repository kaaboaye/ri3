#!/usr/bin/env python3
"""Exercise complete X11/Wayland clipboard transfers through Xwayland's INCR path."""
import os
import shutil
import struct
import sys
import threading
import time

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import wayland as wayland_fuzz  # noqa: E402
from wayland import resources, start, witness  # noqa: E402
from wl import Wayland  # noqa: E402
from wm import VERSION  # noqa: E402
from x11 import X11  # noqa: E402

wayland_fuzz.SCRATCH = "/tmp/claude-1000/ri3/fuzz-x11-dnd-incr-hostile-clients"
SIZE = 3 * 1024 * 1024 + 97
CHUNK = 32768
MIME = "text/plain;charset=utf-8"


def pattern(size):
    return (b"ri3-incr-0123456789-" * ((size + 19) // 20))[:size]


def selection_notify(x, requestor, selection, target, prop, timestamp):
    event = struct.pack("<BBHIIIII8x", 31, 0, 0, timestamp, requestor, selection, target, prop)
    x.request(25, 0, struct.pack("<II", requestor, 0) + event)
    x.sync()


def request(x, target, timeout=3):
    event = x.wait_event(lambda e: e[0] & 127 == 30 and struct.unpack_from("<I", e, 20)[0] == x.atom(target), timeout)
    if not event:
        raise AssertionError(f"X11 owner got no request for {target}")
    return struct.unpack_from("<IIIII", event, 4)


def x11_to_wayland(wm, x, receiver, abort_after=None, chunk_size=CHUNK, terminate_after=None,
                   overlap=False, stall_after=None):
    owner = x.create()
    x.request(22, 0, struct.pack("<III", owner, x.atom("CLIPBOARD"), 0))
    x.sync()
    timestamp, _, requestor, selection, target = request(x, "TARGETS")
    prop = x.atom("_WL_SELECTION")
    x.atoms_property(requestor, "_WL_SELECTION", ["TARGETS", "UTF8_STRING"])
    selection_notify(x, requestor, selection, target, prop, timestamp)
    offers = []
    device = receiver.bind("zwlr_data_control_manager_v1").get_data_device(receiver.bind("wl_seat"))
    device.on["data_offer"] = lambda offer: offers.append(offer)
    if not receiver.dispatch_until(lambda: bool(offers), 3):
        raise AssertionError("Wayland did not receive X11 clipboard offer")
    receiver.roundtrip()
    read_fd, fd = os.pipe()
    received = bytearray()
    def read():
        with os.fdopen(read_fd, "rb", buffering=0) as stream:
            while part := stream.read(CHUNK):
                received.extend(part)
    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    try:
        offers[-1].receive(MIME, fd)
        receiver.flush()
        os.close(fd)
        fd = -1
        timestamp, _, requestor, selection, target = request(x, "UTF8_STRING")
        x.request(2, 0, struct.pack("<II", requestor, 1 << 11) + struct.pack("<I", 1 << 22))
        x.numbers(requestor, "_WL_SELECTION", "INCR", SIZE)
        selection_notify(x, requestor, selection, target, prop, timestamp)
        data = pattern(SIZE)
        started = time.monotonic()
        for at in range(0, SIZE, chunk_size):
            deleted = x.wait_event(lambda e: e[0] & 127 == 28 and e[16] == 1 and
                                   struct.unpack_from("<II", e, 4) == (requestor, prop), 3)
            if not deleted:
                raise AssertionError(f"ri3 stopped acknowledging INCR after {at} bytes; "
                                     f"X11 errors={x.errors}, log={wm.log()[-1500:]}")
            x.property(requestor, "_WL_SELECTION", "UTF8_STRING", 8, data[at:at + chunk_size])
            x.sync()
            if stall_after is not None and at + chunk_size >= stall_after:
                # The owner stays alive but never sends the required zero-length chunk: ri3 closes the
                # transfer after 5 s without progress.
                reader.join(8)
                if reader.is_alive():
                    raise AssertionError("X11 owner withheld final INCR chunk; Wayland receiver stayed open")
                wm.ipc.ask(VERSION)
                return time.monotonic() - started
            if overlap:
                # The owner sends the next value without waiting for its property to be deleted.
                x.property(requestor, "_WL_SELECTION", "CARDINAL", 32, struct.pack("<I", 0xffffffff))
                x.destroy(owner)
                x.sync()
                reader.join(3)
                if reader.is_alive():
                    raise AssertionError("overlapping INCR chunks left the Wayland receiver open")
                wm.ipc.ask(VERSION)
                return time.monotonic() - started
            if abort_after is not None and at >= abort_after:
                x.destroy(owner)
                x.sync()
                reader.join(3)
                if reader.is_alive():
                    raise AssertionError("Wayland receiver stayed open after X11 owner vanished")
                wm.ipc.ask(VERSION)
                return time.monotonic() - started
            if terminate_after is not None and at + chunk_size >= terminate_after:
                if not x.wait_event(lambda e: e[0] & 127 == 28 and e[16] == 1 and
                                    struct.unpack_from("<II", e, 4) == (requestor, prop), 3):
                    raise AssertionError("ri3 did not acknowledge a large INCR chunk")
                x.property(requestor, "_WL_SELECTION", "UTF8_STRING", 8, b"")
                x.sync()
                reader.join(3)
                if reader.is_alive() or received != data[:at + chunk_size]:
                    raise AssertionError(f"early zero INCR chunk gave {len(received)} bytes")
                return time.monotonic() - started
        if not x.wait_event(lambda e: e[0] & 127 == 28 and e[16] == 1 and
                            struct.unpack_from("<II", e, 4) == (requestor, prop), 3):
            raise AssertionError("ri3 did not acknowledge the final INCR chunk")
        x.property(requestor, "_WL_SELECTION", "UTF8_STRING", 8, b"")
        x.sync()
        reader.join(3)
        if reader.is_alive() or received != data:
            raise AssertionError(f"X11 -> Wayland data differ; got {len(received)} of {SIZE} bytes")
        return time.monotonic() - started
    finally:
        if fd >= 0:
            os.close(fd)


def wayland_to_x11(wm, x, sender):
    manager = sender.bind("zwlr_data_control_manager_v1")
    source = manager.create_data_source()
    source.offer(MIME)
    data = pattern(SIZE)
    writers = []
    errors = []

    def write(fd):
        try:
            with os.fdopen(fd, "wb", buffering=0) as stream:
                remaining = memoryview(data)
                while remaining:
                    remaining = remaining[stream.write(remaining):]
        except Exception as error:
            errors.append(error)

    source.on["send"] = lambda mime, fd: writers.append(threading.Thread(target=write, args=(fd,), daemon=True)) or writers[-1].start()
    manager.get_data_device(sender.bind("wl_seat")).set_selection(source)
    sender.roundtrip()
    requestor = x.create()
    x.text(requestor, "_NET_WM_NAME", "incr-requestor")
    x.map(requestor)
    x.sync()
    if not wm.wait(lambda: requestor in wm.names()):
        raise AssertionError("X11 requestor was not mapped")
    wm.command('[title="incr-requestor"] focus')
    x.request(2, 0, struct.pack("<II", requestor, 1 << 11) + struct.pack("<I", 1 << 22))
    x.request(24, 0, struct.pack("<IIIII", requestor, x.atom("CLIPBOARD"), x.atom("UTF8_STRING"),
                                  x.atom("RI3_TEST_DATA"), 0))
    x.sync()
    if not sender.dispatch_until(lambda: bool(writers), 3):
        raise AssertionError("Wayland owner did not receive X11 request")
    started = time.monotonic()
    if not x.wait_event(lambda e: e[0] & 127 == 31 and struct.unpack_from("<I", e, 8)[0] == requestor, 3):
        raise AssertionError("X11 requestor got no SelectionNotify")
    prop = x.atom("RI3_TEST_DATA")
    reply = x.reply(x.request(20, 0, struct.pack("<IIIII", requestor, prop, 0, 0, 0x1fffff)))
    if not reply or struct.unpack_from("<I", reply, 8)[0] != x.atom("INCR"):
        raise AssertionError("Wayland -> X11 transfer did not use INCR")
    result = bytearray()
    x.poll()  # Discard the notification for the initial INCR marker.
    x.delete_property(requestor, "RI3_TEST_DATA")
    while True:
        if not x.wait_event(lambda e: e[0] & 127 == 28 and e[16] == 0 and
                            struct.unpack_from("<II", e, 4) == (requestor, prop), 3):
            raise AssertionError(f"X11 got no next INCR chunk after {len(result)} bytes")
        reply = x.reply(x.request(20, 0, struct.pack("<IIIII", requestor, prop, 0, 0, 0x1fffff)))
        if not reply:
            raise AssertionError("INCR property disappeared")
        count = struct.unpack_from("<I", reply, 16)[0]
        if count == 0:
            break
        result.extend(reply[32:32 + count])
        x.delete_property(requestor, "RI3_TEST_DATA")
    if result != data:
        raise AssertionError(f"Wayland -> X11 data differ: {len(result)} of {SIZE} bytes")
    writers[0].join(3)
    if writers[0].is_alive() or errors:
        raise AssertionError(f"Wayland writer did not finish: {errors}")
    return time.monotonic() - started


def stalled_x11_requestor(wm, x):
    """An X11 reader starts INCR but never deletes its marker property."""
    sender = Wayland(wm.wayland)
    requestor = None
    writer = None
    try:
        manager = sender.bind("zwlr_data_control_manager_v1")
        source = manager.create_data_source()
        source.offer(MIME)
        data = pattern(12 * 1024 * 1024)
        writers = []

        def write(fd):
            try:
                with os.fdopen(fd, "wb", buffering=0) as stream:
                    remaining = memoryview(data)
                    while remaining:
                        remaining = remaining[stream.write(remaining):]
            except BrokenPipeError:
                pass  # The requestor is destroyed at the end of this test.

        def send(_mime, fd):
            nonlocal writer
            writer = threading.Thread(target=write, args=(fd,), daemon=True)
            writers.append(writer)
            writer.start()

        source.on["send"] = send
        manager.get_data_device(sender.bind("wl_seat")).set_selection(source)
        sender.roundtrip()
        requestor = x.create()
        x.text(requestor, "_NET_WM_NAME", "stalled-incr-requestor")
        x.map(requestor)
        x.sync()
        if not wm.wait(lambda: requestor in wm.names()):
            raise AssertionError("stalled X11 requestor was not mapped")
        wm.command('[title="stalled-incr-requestor"] focus')
        before = resources(wm.process.pid)
        x.request(24, 0, struct.pack("<IIIII", requestor, x.atom("CLIPBOARD"), x.atom("UTF8_STRING"),
                                      x.atom("RI3_STALLED_DATA"), 0))
        x.sync()
        if not sender.dispatch_until(lambda: bool(writers), 3):
            raise AssertionError("Wayland owner got no request from stalled X11 client")
        if not x.wait_event(lambda e: e[0] & 127 == 31 and struct.unpack_from("<I", e, 8)[0] == requestor, 3):
            raise AssertionError("stalled X11 requestor got no SelectionNotify")
        marker = x.reply(x.request(20, 0, struct.pack("<IIIII", requestor, x.atom("RI3_STALLED_DATA"), 0, 0, 8)))
        if not marker or struct.unpack_from("<I", marker, 8)[0] != x.atom("INCR"):
            raise AssertionError("stalled X11 requestor did not receive INCR marker")
        writer.join(0.4)
        wm.ipc.ask(VERSION)
        after = resources(wm.process.pid)
        if after[0] > before[0] + 4096:
            raise AssertionError(f"stalled X11 INCR held too much memory: {before} -> {after}")
        writer.join(8)  # ri3 closes the transfer after 5 s without progress
        if writer.is_alive():
            raise AssertionError("X11 requestor kept its INCR property; Wayland writer stayed open")
        wm.ipc.ask(VERSION)
        return before, after
    finally:
        if requestor:
            x.destroy(requestor)
            x.sync()
        if writer:
            writer.join(3)
        sender.close()


def main():
    path, wm = start(xwayland=True)
    clients = []
    try:
        good, _, input_, _, _ = witness(wm)
        clients.extend([good, input_])
        x = X11(wm.environment["DISPLAY"])
        clients.append(x)
        receiver = Wayland(wm.wayland)
        clients.append(receiver)
        before = resources(wm.process.pid)
        duration = x11_to_wayland(wm, x, receiver)
        wm.ipc.ask(VERSION)
        print(f"X11 -> Wayland INCR: {SIZE} bytes in {duration:.3f} s, resources {before} -> {resources(wm.process.pid)}")
        sender = Wayland(wm.wayland)
        clients.append(sender)
        duration = wayland_to_x11(wm, x, sender)
        wm.ipc.ask(VERSION)
        print(f"Wayland -> X11 INCR: {SIZE} bytes in {duration:.3f} s")
        duration = x11_to_wayland(wm, x, receiver, abort_after=CHUNK)
        print(f"X11 owner vanished during INCR: receiver closed in {duration:.3f} s")
        duration = x11_to_wayland(wm, x, receiver, chunk_size=128 * 1024, terminate_after=128 * 1024)
        print(f"X11 large INCR chunk then early zero: 131072 bytes in {duration:.3f} s")
        duration = x11_to_wayland(wm, x, receiver, overlap=True)
        print(f"X11 overlapping INCR chunks then owner vanished: receiver closed in {duration:.3f} s")
        duration = x11_to_wayland(wm, x, receiver, stall_after=CHUNK)
        print(f"X11 owner withheld final INCR chunk: receiver closed in {duration:.3f} s")
        duration = x11_to_wayland(wm, x, receiver, terminate_after=CHUNK)
        print(f"Next X11 -> Wayland paste succeeded in {duration:.3f} s")
        for repeat in range(1):
            before, after = stalled_x11_requestor(wm, x)
            wm.ipc.ask(VERSION)
            wm.wait(lambda: resources(wm.process.pid)[1] <= before[1] + 1, 1)
            settled = resources(wm.process.pid)
            if settled[1] > before[1] + 1:
                raise AssertionError(f"descriptors remained after stalled transfer: {before} -> {settled}")
            print(f"X11 requestor stalled during INCR #{repeat + 1}: ri3 resources {before} -> {after} -> {settled}")
        recovery_sender = Wayland(wm.wayland)
        clients.append(recovery_sender)
        duration = wayland_to_x11(wm, x, recovery_sender)
        print(f"Next Wayland -> X11 paste succeeded in {duration:.3f} s")
    finally:
        for client in clients:
            client.close()
        wm.stop()
        shutil.rmtree(path, ignore_errors=True)
        try:
            os.rmdir(wayland_fuzz.SCRATCH)
        except OSError:
            pass


if __name__ == "__main__":
    main()
