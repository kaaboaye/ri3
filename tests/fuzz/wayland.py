#!/usr/bin/env python3
"""Fuzz the XML-described Wayland requests against a private headless ri3.

    ./dev python3 tests/fuzz/wayland.py --seconds 60 --seed 1
    ./dev python3 tests/fuzz/wayland.py --show 17
    ./dev python3 tests/fuzz/wayland.py --replay tests/fuzz/cases/wayland/*.json

One seed targets one advertised global. A sweep of as many seeds as globals targets all of them.
Each JSON case lists the exact messages, including fd kinds and object IDs, so it can be replayed
without the generator. Bad clients may receive a protocol error; the compositor and a separate
well-behaved window must keep answering. No host display, bus, or IPC socket is inherited.
"""
import argparse
import json
import os
import random
import shutil
import socket
import sys
import tempfile
import time
import traceback

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from wl import ProtocolError, Toplevel, Wayland, interfaces, screenshot  # noqa: E402
from wm import Ri3, TREE, VERSION  # noqa: E402

SCRATCH = "/tmp/claude-1000/ri3/bughunt6"
NUMBERS = [0, 1, 2, 4, 16, 4096, 65535, 0x7fffffff, -1, -2, -0x80000000]
PRIVILEGED = {"zwlr_screencopy_manager_v1", "ext_image_copy_capture_manager_v1",
              "ext_output_image_capture_source_manager_v1", "ext_foreign_toplevel_image_capture_source_manager_v1",
              "zwlr_virtual_pointer_manager_v1", "zwp_virtual_keyboard_manager_v1",
              "zwlr_output_manager_v1", "zwlr_output_power_manager_v1", "zwlr_gamma_control_manager_v1",
              "ext_session_lock_manager_v1", "zwlr_layer_shell_v1", "zwp_input_method_manager_v2",
              "ext_foreign_toplevel_list_v1", "zwlr_foreign_toplevel_manager_v1", "ext_workspace_manager_v1",
              "zwlr_data_control_manager_v1", "ext_data_control_manager_v1", "wp_security_context_manager_v1",
              "xdg_session_manager_v1"}


def directory():
    os.makedirs(SCRATCH, mode=0o700, exist_ok=True)
    return tempfile.mkdtemp(prefix="case-", dir=SCRATCH)


def start(backend="headless", xwayland=False):
    path = directory()
    env = {"DBUS_SESSION_BUS_ADDRESS": f"unix:path={path}/no-bus", "XDG_STATE_HOME": f"{path}/state",
           "XDG_CONFIG_HOME": f"{path}/config", "XDG_DATA_HOME": f"{path}/data"}
    try:
        wm = Ri3(path, ["font pango:DejaVu Sans Mono 10"], [(1280, 720, 0, 0)], env=env,
                 backend=backend, x11=xwayland)
        return path, wm
    except Exception:
        shutil.rmtree(path, ignore_errors=True)
        raise


def resources(pid):
    with open(f"/proc/{pid}/status") as file:
        status = file.read()
    rss = next(int(line.split()[1]) for line in status.splitlines() if line.startswith("VmRSS:"))
    return rss, len(os.listdir(f"/proc/{pid}/fd"))


def witness(wm):
    good = Wayland(wm.wayland)
    top = Toplevel(good, "fuzz-witness", "fuzz-witness", 0x00ff00)
    good.roundtrip()
    if not top.buffer:
        raise AssertionError("the witness window did not draw")
    # Keep one buffer for the witness. Layout changes caused by a test client should not make
    # this test client allocate a new shm pool on every configure and skew the leak measurement.
    def configured(serial):
        top.configures += 1
        top.serial = serial
        top.xdg.ack_configure(serial)
        top.surface.commit()
    top.xdg.on["configure"] = configured
    good.roundtrip()
    if "fuzz-witness" not in json.dumps(wm.ipc.ask(TREE)):
        raise AssertionError("the witness window is missing from IPC")
    seat = good.bind("wl_seat")
    pointer = seat.get_pointer()
    received = []
    pointer.on["enter"] = lambda *_: received.append("enter")
    pointer.on["motion"] = lambda *_: received.append("motion")
    pointer.on["button"] = lambda *_: received.append("button")
    input_ = Wayland(wm.wayland)
    vp = input_.bind("zwlr_virtual_pointer_manager_v1").create_virtual_pointer(None)
    vp.motion_absolute(0, 640, 360, 1280, 720)
    vp.frame()
    input_.roundtrip()
    if not good.dispatch_until(lambda: bool(received), 2):
        raise AssertionError("the witness window received no pointer input")
    return good, top, input_, vp, received


def check(wm, good, received, vp, case, before, limit=(32 * 1024, 8)):
    if wm.process.poll() is not None:
        raise AssertionError(f"ri3 exited: {wm.process.returncode}")
    wm.ipc.ask(VERSION)
    good.roundtrip()
    if "fuzz-witness" not in json.dumps(wm.ipc.ask(TREE)):
        raise AssertionError("the witness window stopped drawing")
    # A session lock intentionally keeps input away even if the locker dies. Foreign toplevel
    # management can also deliberately minimize the witness, as a taskbar would.
    if case["target"] not in ("ext_session_lock_manager_v1", "zwlr_foreign_toplevel_manager_v1"):
        received.clear()
        vp.motion_absolute(0, 300, 300, 1280, 720)
        vp.frame()
        vp.motion_absolute(1, 640, 360, 1280, 720)
        vp.frame()
        vp.connection.roundtrip()
        if not good.dispatch_until(lambda: bool(received), 2):
            raise AssertionError("the witness window stopped receiving input")
    log = wm.log()
    if "panicked at" in log or "thread '" in log and "panicked" in log:
        raise AssertionError("ri3 panicked")
    after = resources(wm.process.pid)
    # Binding a new protocol can initialize caches once; sustained growth is checked across repeats.
    if after[1] > before[1] + limit[1]:
        raise AssertionError(f"descriptor leak: {before[1]} -> {after[1]}")
    if after[0] > before[0] + limit[0]:
        raise AssertionError(f"memory growth: {before[0]} -> {after[0]} KiB")
    return after


def security_context(wm, path):
    """The socket created by security-context must advertise none of the privileged globals."""
    owner = Wayland(wm.wayland)
    if "xwayland_shell_v1" in {name for _, name, _ in owner.globals}:
        owner.close()
        raise AssertionError("ordinary client sees xwayland-shell")
    listener = socket.socket(socket.AF_UNIX)
    sandbox_path = f"{path}/sandbox.sock"
    listener.bind(sandbox_path)
    listener.listen(4)
    close_read, close_write = os.pipe()
    sandbox = None
    try:
        manager = owner.bind("wp_security_context_manager_v1")
        context = manager.create_listener(listener.fileno(), close_read)
        context.set_sandbox_engine("ri3-fuzz")
        context.set_app_id("org.ri3.Fuzz")
        context.commit()
        owner.roundtrip()
        sandbox = Wayland(sandbox_path)
        names = {name for _, name, _ in sandbox.globals}
        exposed = names & PRIVILEGED
        if exposed:
            raise AssertionError(f"sandbox sees privileged globals: {sorted(exposed)}")
        if "wl_compositor" not in names or "xdg_wm_base" not in names:
            raise AssertionError("sandbox cannot use ordinary Wayland windows")
        return len(names)
    finally:
        if sandbox:
            sandbox.close()
        owner.close()
        listener.close()
        os.close(close_read)
        os.close(close_write)


def data_control_fd(closed, backend="headless"):
    """Transfer at most 64 KiB, or a pipe whose reader has closed, through data-control."""
    path, wm = start(backend)
    clients = []
    try:
        good, top, input_, vp, received = witness(wm)
        clients.extend([good, input_])
        before = resources(wm.process.pid)
        sender, receiver = Wayland(wm.wayland), Wayland(wm.wayland)
        clients.extend([sender, receiver])
        offer = []
        manager = receiver.bind("zwlr_data_control_manager_v1")
        device = manager.get_data_device(receiver.bind("wl_seat"))
        device.on["data_offer"] = lambda obj: offer.append(obj)
        receiver.roundtrip()
        manager = sender.bind("zwlr_data_control_manager_v1")
        source = manager.create_data_source()
        sent = []

        def send(mime, fd):
            try:
                try:
                    sent.append(os.write(fd, b"x" * 65536))
                except BrokenPipeError:
                    sent.append("closed")
            finally:
                os.close(fd)

        source.on["send"] = send
        source.offer("text/plain")
        manager.get_data_device(sender.bind("wl_seat")).set_selection(source)
        sender.roundtrip()
        if not receiver.dispatch_until(lambda: bool(offer), 2):
            raise AssertionError("data-control gave no offer")
        if closed:
            read, write = os.pipe()
            os.close(read)
            fd = write
        else:
            fd = os.memfd_create("fuzz-selection", os.MFD_CLOEXEC)
            os.ftruncate(fd, 65536)
        try:
            offer[-1].receive("text/plain", fd)
            receiver.flush()
            if not sender.dispatch_until(lambda: bool(sent), 2):
                raise AssertionError("data-control did not deliver the fd")
            if closed and sent != ["closed"]:
                raise AssertionError(f"closed pipe was not observed: {sent}")
            if not closed and (sent != [65536] or os.pread(fd, 65536, 0) != b"x" * 65536):
                raise AssertionError(f"64 KiB transfer was not completed: {sent}")
        finally:
            os.close(fd)
        close_client(sender)
        close_client(receiver)
        time.sleep(0.1)
        check(wm, good, received, vp, {"target": "zwlr_data_control_manager_v1"}, before)
    finally:
        for client in clients:
            if client.sock.fileno() >= 0:
                close_client(client)
        wm.stop()
        shutil.rmtree(path, ignore_errors=True)


def focused_selection_fd(primary, closed, backend="headless"):
    """Transfer through core data-device or primary-selection with two focused clients."""
    path, wm = start(backend)
    clients = []
    try:
        good, top, input_, vp, received = witness(wm)
        clients.extend([good, input_])
        before = resources(wm.process.pid)
        sender, receiver = Wayland(wm.wayland), Wayland(wm.wayland)
        clients.extend([sender, receiver])
        serials = []
        keyboard = sender.bind("wl_seat").get_keyboard()
        keyboard.on["enter"] = lambda serial, *_: serials.append(serial)
        Toplevel(sender, "fuzz-sender", "fuzz-sender")
        # A window hears of the focus once it has drawn.
        if not sender.dispatch_until(lambda: bool(serials), 2):
            raise AssertionError("selection source received no keyboard serial")
        protocol = "zwp_primary_selection_device_manager_v1" if primary else "wl_data_device_manager"
        manager = sender.bind(protocol)
        source = manager.create_source() if primary else manager.create_data_source()
        source.offer("text/plain")
        sent = []

        def send(mime, fd):
            try:
                try:
                    sent.append(os.write(fd, b"x" * 65536))
                except BrokenPipeError:
                    sent.append("closed")
            finally:
                os.close(fd)

        source.on["send"] = send
        source_device = manager.get_device(sender.bind("wl_seat")) if primary else manager.get_data_device(sender.bind("wl_seat"))
        source_device.set_selection(source, serials[-1])
        sender.roundtrip()
        offers = []
        manager = receiver.bind(protocol)
        target_device = manager.get_device(receiver.bind("wl_seat")) if primary else manager.get_data_device(receiver.bind("wl_seat"))
        target_device.on["data_offer"] = lambda offer: offers.append(offer)
        Toplevel(receiver, "fuzz-receiver", "fuzz-receiver")
        if not receiver.dispatch_until(lambda: bool(offers), 2):
            raise AssertionError("selection target received no offer")
        if closed:
            read, fd = os.pipe()
            os.close(read)
        else:
            fd = os.memfd_create("fuzz-selection", os.MFD_CLOEXEC)
            os.ftruncate(fd, 65536)
        try:
            offers[-1].receive("text/plain", fd)
            receiver.flush()
            if not sender.dispatch_until(lambda: bool(sent), 2):
                raise AssertionError("selection source received no transfer fd")
            if closed and sent != ["closed"]:
                raise AssertionError(f"closed pipe was not observed: {sent}")
            if not closed and (sent != [65536] or os.pread(fd, 65536, 0) != b"x" * 65536):
                raise AssertionError(f"64 KiB transfer was not completed: {sent}")
        finally:
            os.close(fd)
        close_client(sender)
        close_client(receiver)
        time.sleep(0.1)
        check(wm, good, received, vp, {"target": protocol}, before)
    finally:
        for client in clients:
            if client.sock.fileno() >= 0:
                close_client(client)
        wm.stop()
        shutil.rmtree(path, ignore_errors=True)


def fd_for(kind):
    if kind == "pipe":
        read, write = os.pipe()
        os.close(write)
        return read
    fd = os.memfd_create("fuzz-shm", os.MFD_CLOEXEC)
    os.ftruncate(fd, 4096 if kind == "shm" else 0)
    return fd


def value(kind, interface, connection, rng):
    if kind == "object":
        candidates = [obj for obj in connection.objects.values() if obj.interface == interface]
        return {"object": rng.choice(candidates).number} if candidates and rng.randrange(5) else None
    if kind == "fd":
        return {"fd": rng.choice(["shm", "shm", "empty", "pipe"])}
    if kind == "fixed":
        return rng.choice([0, 0.5, 1, -1, 1024, -1024, 100000])
    if kind in ("uint", "int"):
        return rng.choice(NUMBERS)
    if kind == "string":
        return rng.choice(["", "fuzz", "A" * 64, "../bad", "\u00e9"])
    if kind == "array":
        return rng.choice(["", "00000000", "ffffffff", "0000008000000080"])
    raise ValueError(f"unknown argument kind {kind}")


def call(connection, step):
    if step[0] == "screencopy":
        screenshot(connection, connection.bind("wl_output"))
        return None
    if step[0] == "wait_configure":
        count = step[1] if len(step) > 1 else 1
        if not connection.dispatch_until(lambda: len(getattr(connection, "_configures", [])) >= count, 2):
            raise TimeoutError("xdg_surface sent no configure")
        return None
    if step[0] == "memfd":
        if not 0 <= step[2] <= 65536:
            raise ValueError("test memfd must stay within 64 KiB")
        fd = os.memfd_create("fuzz-pool", os.MFD_CLOEXEC)
        os.ftruncate(fd, step[2])
        connection._fuzz_fds = getattr(connection, "_fuzz_fds", {})
        connection._fuzz_fds[step[1]] = fd
        return None
    if step[0] == "truncate":
        if not 0 <= step[2] <= 65536:
            raise ValueError("test memfd must stay within 64 KiB")
        os.ftruncate(connection._fuzz_fds[step[1]], step[2])
        return None
    if step[0] == "close_fd":
        os.close(connection._fuzz_fds.pop(step[1]))
        return None
    if step[0] == "sync":
        connection.roundtrip(timeout=0.5)
        return None
    if step[0] == "bind":
        obj = connection.bind(step[1], new=True)
        if obj is None:
            raise ValueError(f"not advertised: {step[1]}")
        if obj.interface == "zwlr_output_manager_v1":
            obj.on["done"] = lambda serial: setattr(connection, "_output_done", serial)
        return obj
    _, number, method, saved = step
    obj = connection.objects[number]
    message = obj.requests[method]
    values, opened = [], []
    try:
        for (kind, _), item in zip((arg for arg in message.args if arg[0] != "new_id"), saved):
            if kind == "object":
                if item and "object_interface" in item:
                    values.append(next(obj for obj in connection.objects.values() if obj.interface == item["object_interface"]))
                else:
                    values.append(connection.objects[item["object"]] if item else None)
            elif kind == "fd":
                fd = connection._fuzz_fds[item["fd_ref"]] if "fd_ref" in item else fd_for(item["fd"])
                values.append(fd)
                if "fd_ref" not in item:
                    opened.append(fd)
            elif kind == "array":
                values.append(bytes.fromhex(item))
            elif item == "@configure" and kind in ("uint", "int"):
                values.append(connection._last_configure)
            elif item == "@previous_configure" and kind in ("uint", "int"):
                values.append(connection._configures[-2])
            elif item == "@output_done" and kind in ("uint", "int"):
                values.append(connection._output_done)
            else:
                values.append(item)
        result = getattr(obj, method)(*values)
        if result is not None and result.interface == "xdg_surface":
            connection._configures = getattr(connection, "_configures", [])
            def configured(serial):
                connection._last_configure = serial
                connection._configures.append(serial)
            result.on["configure"] = configured
        connection.flush()
        return result
    finally:
        for fd in opened:
            os.close(fd)


def add(connection, steps, step):
    steps.append(step)
    return call(connection, step)


def basics(connection, steps):
    """Useful, valid parents for requests that need objects, roles, buffers or a seat."""
    compositor = add(connection, steps, ["bind", "wl_compositor"])
    surface = add(connection, steps, ["call", compositor.number, "create_surface", []])
    add(connection, steps, ["call", compositor.number, "create_surface", []])
    seat = add(connection, steps, ["bind", "wl_seat"])
    add(connection, steps, ["call", seat.number, "get_pointer", []])
    add(connection, steps, ["call", seat.number, "get_keyboard", []])
    add(connection, steps, ["bind", "wl_output"])
    shm = add(connection, steps, ["bind", "wl_shm"])
    pool = add(connection, steps, ["call", shm.number, "create_pool", [{"fd": "shm"}, 4096]])
    add(connection, steps, ["call", pool.number, "create_buffer", [0, 16, 16, 64, 0]])
    shell = add(connection, steps, ["bind", "xdg_wm_base"])
    xdg = add(connection, steps, ["call", shell.number, "get_xdg_surface", [{"object": surface.number}]])
    add(connection, steps, ["call", xdg.number, "get_toplevel", []])
    add(connection, steps, ["call", surface.number, "commit", []])
    positioner = add(connection, steps, ["call", shell.number, "create_positioner", []])
    add(connection, steps, ["call", positioner.number, "set_size", [32, 32]])
    add(connection, steps, ["call", positioner.number, "set_anchor_rect", [0, 0, 16, 16]])
    add(connection, steps, ["sync"])


def generate(connection, seed, names, count=12):
    rng = random.Random(seed)
    target = names[(seed - 1) % len(names)]
    steps = []
    basics(connection, steps)
    basic_ids = set(connection.objects)
    root = add(connection, steps, ["bind", target])
    active = [root]
    root_requests = []
    for index in range(count):
        # Objects from events (foreign toplevel handles, offers, workspace handles) are fuzz targets too.
        active = [obj for obj in connection.objects.values() if obj.number not in basic_ids]
        if not active:
            break
        # The first request rotates through methods, then descend into children where possible.
        obj = root if root in active and (index == 0 or rng.randrange(4) == 0) else rng.choice(active)
        methods = list(obj.requests.values())
        if not methods:
            break
        message = methods[((seed - 1) // len(names)) % len(methods)] if index == 0 else rng.choice(methods)
        args = [value(kind, iface, connection, rng) for kind, iface in message.args if kind != "new_id"]
        # These fields can ask the server to map or allocate huge resources. Edge values stay small there;
        # offsets, serials, protocol enums and rectangles still get full 32-bit boundary values.
        if obj.interface == "wl_shm" and message.name == "create_pool":
            args[1] = rng.choice([-1, 0, 1, 4096, 8192])
        if obj.interface == "wl_shm_pool" and message.name == "resize":
            args[0] = rng.choice([-1, 0, 1, 2048, 4096, 8192])
        if obj.interface == "wl_shm_pool" and message.name == "create_buffer":
            args[1:4] = [rng.choice([-1, 0, 1, 16, 64]), rng.choice([-1, 0, 1, 16, 64]),
                         rng.choice([-1, 0, 4, 64, 256])]
        step = ["call", obj.number, message.name, args]
        if obj == root:
            root_requests.append(message.name)
        try:
            child = add(connection, steps, step)
            if child:
                active.append(child)
            add(connection, steps, ["sync"])
        except TimeoutError:
            raise
        except (ProtocolError, ConnectionError, OSError):
            break
    return {"seed": seed, "target": target, "root_requests": root_requests, "steps": steps}


def play(connection, case, verbose=False):
    error = None
    for step in case["steps"]:
        if verbose:
            print(step)
        try:
            call(connection, step)
        except TimeoutError:
            raise
        except (ProtocolError, ConnectionError, OSError) as exc:
            error = str(exc)
            break
    return error


def close_client(connection):
    for fd in getattr(connection, "_fuzz_fds", {}).values():
        os.close(fd)
    connection.close()


def one(seed=None, case=None, verbose=False, count=12, backend="headless", repeat=1):
    backend = case.get("backend", backend) if case else backend
    path, wm = start(backend)
    clients = []
    try:
        good, top, input_, vp, received = witness(wm)
        clients.extend([good, input_])
        before = resources(wm.process.pid)
        bad = Wayland(wm.wayland)
        clients.append(bad)
        names = sorted({name for _, name, _ in bad.globals})
        missing = sorted(set(names) - set(interfaces()))
        if missing:
            raise AssertionError(f"no protocol XML for advertised globals: {missing}")
        if case is None:
            case = generate(bad, seed, names, count)
            case["backend"] = backend
            # Generation sent the messages already. The replay path uses precisely these saved messages.
            error = bad.error
        else:
            error = play(bad, case, verbose)
        close_client(bad)
        wm.ipc.ask(VERSION)
        # Wayland disconnect cleanup runs in a later event-loop turn than the IPC reply.
        time.sleep(0.1)
        after = check(wm, good, received, vp, case, before)
        warmup = None
        for iteration in range(1, repeat):
            bad = Wayland(wm.wayland)
            clients.append(bad)
            play(bad, case)
            close_client(bad)
            time.sleep(0.1)
            after = check(wm, good, received, vp, case, warmup or after,
                          limit=(16 * 1024 if warmup else 32 * 1024, 4 if warmup else 8))
            if iteration == 1:
                warmup = after
        return case, error, None
    except Exception as exc:
        return case, None, f"{type(exc).__name__}: {exc}\n{traceback.format_exc()}\nri3 log:\n{wm.log()[-12000:]}"
    finally:
        for client in clients:
            if client.sock.fileno() >= 0:
                close_client(client)
        wm.stop()
        shutil.rmtree(path, ignore_errors=True)


def shrink(case, signature, seconds=15, repeat=1):
    """Remove every message that can be removed while keeping the same invariant failure."""
    end = time.monotonic() + seconds
    steps = case["steps"][:]
    width = max(1, len(steps) // 2)
    while width and time.monotonic() < end:
        reduced = False
        for at in range(0, len(steps), width):
            trial = {**case, "steps": steps[:at] + steps[at + width:]}
            _, _, failure = one(case=trial, repeat=repeat)
            if failure and failure.splitlines()[0] == signature:
                steps = trial["steps"]
                reduced = True
                break
        if not reduced:
            width //= 2
    return {**case, "steps": steps}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--cases", type=int, default=0)
    parser.add_argument("--steps", type=int, default=12)
    parser.add_argument("--repeat", type=int, default=1, help="replay each case on fresh clients of one ri3 (resource leaks)")
    parser.add_argument("--backend", choices=["headless", "headless-gpu"], default="headless")
    parser.add_argument("--security", action="store_true", help="probe a security-context socket")
    parser.add_argument("--xwayland", action="store_true", help="with --security, start Xwayland and test its global filter")
    parser.add_argument("--fd-cases", action="store_true", help="probe large and closed transfer fds")
    parser.add_argument("--show", type=int)
    parser.add_argument("--replay", nargs="+")
    parser.add_argument("--out", default=SCRATCH)
    options = parser.parse_args()
    if options.repeat < 1:
        parser.error("--repeat must be positive")
    if options.security:
        path, wm = start(options.backend, xwayland=options.xwayland)
        try:
            if options.xwayland:
                deadline = time.monotonic() + 5
                while "Xwayland is ready" not in wm.log():
                    if time.monotonic() >= deadline:
                        raise TimeoutError("Xwayland did not become ready")
                    time.sleep(0.02)
            count = security_context(wm, path)
            print(f"sandbox sees {count} ordinary globals and no privileged globals")
        finally:
            wm.stop()
            shutil.rmtree(path, ignore_errors=True)
        return 0
    if options.fd_cases:
        for closed in (False, True):
            data_control_fd(closed, options.backend)
            print(f"data-control {'closed pipe' if closed else '64 KiB transfer'} passed")
            for primary in (False, True):
                focused_selection_fd(primary, closed, options.backend)
                label = "primary-selection" if primary else "data-device"
                print(f"{label} {'closed pipe' if closed else '64 KiB transfer'} passed")
        return 0
    if options.show is not None or options.replay:
        failed = 0
        for source in options.replay or [None]:
            case = json.load(open(source)) if source else None
            case, error, failure = one(seed=options.show, case=case, verbose=True, count=options.steps,
                                       backend=options.backend, repeat=options.repeat)
            print(f"seed {case and case['seed']}, target {case and case['target']}, protocol error: {error}")
            if source is None and case:
                print(json.dumps(case, indent=2))
            print(failure or "all invariants hold")
            failed += bool(failure)
        return int(bool(failed))
    os.makedirs(options.out, exist_ok=True)
    start_time = time.monotonic()
    good = bad = 0
    targets, root_requests = set(), set()
    seed = options.seed
    while (not options.cases or good + bad < options.cases) and time.monotonic() - start_time < options.seconds:
        case, error, failure = one(seed=seed, count=options.steps, backend=options.backend, repeat=options.repeat)
        if case:
            targets.add(case["target"])
            root_requests.update((case["target"], method) for method in case.get("root_requests", []))
        if failure:
            bad += 1
            print(f"seed {seed}: {failure.splitlines()[0]}", flush=True)
            if case:
                signature = failure.splitlines()[0]
                case = shrink(case, signature, repeat=options.repeat)
                path = f"{options.out}/seed-{seed}.json"
                with open(path, "w") as file:
                    json.dump(case, file, indent=2)
                print(f"  {path}: {len(case['steps'])} messages; replay with --replay {path}", flush=True)
        else:
            good += 1
            if good % 10 == 0:
                print(f"{good} seeds passed through {seed}", flush=True)
        seed += 1
    available = {(name, method) for name in targets for method in interfaces()[name][0]}
    print(f"{good + bad} seeds: {good} passed, {bad} invariant failures; "
          f"{len(targets)} globals, {len(root_requests & available)}/{len(available)} root request kinds sent")
    return int(bool(bad))


if __name__ == "__main__":
    sys.exit(main())
