ri3 on the hardware of a virtual machine: the `udev` backend (DRM/KMS, libinput, logind) with virtual monitors that
can be looked at, plugged and unplugged.

    tests/vm/run.sh                    all scenarios (a minute and a half; the first time it also builds the ri3-vm image)
    tests/vm/run.sh hotplug lock       some of them

    RI3_VM_PROGRAM=ri3-session tests/vm/run.sh                   with ri3 under ri3-session, as a display manager starts it

It prints `ok`/`FAIL` lines; pictures of the monitors at each failure and ri3's logs land in `target/vm/`. The host needs
Docker, `/dev/kvm` and `/dev/dri/renderD128`; nothing touches its display.

To look around by hand, keep a VM running:

    tests/vm/run.sh start                                        (stop it with Ctrl+C)
    tests/vm/run.sh vm type 'cd /src; target/debug/ri3 2>/tmp/ri3.log\n'
    tests/vm/run.sh vm key mod-ret                               see `vm.py` for all commands
    tests/vm/run.sh vm monitor 1 2560x1440
    tests/vm/run.sh vm shot /src/target/vm/now.png 1
    tests/vm/run.sh vm sh 'tail /tmp/ri3.log'                    -r runs it as root, e.g. for /sys/kernel/debug/dri

## How it works

- `docker/vm/Dockerfile` puts QEMU, a kernel and a small initramfs on top of `ri3-dev`. The guest's root file system is
  the container's own, shared read-only over 9p with a writable layer in memory, so it has the libraries and test clients
  ri3 was built with. It boots systemd: logind, udev and getty are the real ones, and the user `dev` is logged in on
  every console. `/src` is the repository (read-only).
- The GPU is virtio-gpu with virgl: the guest's Mesa draws through the host's GPU. It has two monitors, the second one
  unplugged at first. `second_gpu` adds one without a renderer, the kernel's vkms; `gamma` reads its gamma ramps
  (`gamma.py`), which virtio-gpu does not have. `sound` has two sound cards, one of them on USB to unplug. `gestures` makes a touchpad from uinput (`touchpad.py`).
- `vm.py` controls the VM: keyboard and mouse through QMP, commands through a small agent in the guest, monitors through
  one VNC server each. VNC is the only way to see pictures that stay on the GPU, and to plug monitors.
- `kms_trace.py` records with the kernel's function tracer when monitors are turned off, get a mode or show the console. The
  `restart` scenarios use it: the monitors must not lose their signal, however short.
- `scenarios.py` starts ri3 by typing on the console and checks the monitors' pictures, ri3's IPC and the kernel's view
  in `/sys/kernel/debug/dri/*/state`. Every scenario ends by leaving ri3 and fails if it logged warnings.

## Limits

- The kernel hides virtio's cursor plane from ri3 (a VM's pointer has to stay in step with the host's), so the pointer is
  part of the picture. vkms has a usable cursor plane, but cannot see what virgl drew: only planes and positions are
  checked there.
- The guest cannot suspend: its root file system would not survive.
- The virtual GPU cannot show Chromium's own buffers (`Failed to add framebuffer` in smithay's trace log), so ri3 always
  draws them there. `scanout` uses a client where it can.
- No modifiers, no bandwidth limits, no real vblank: see "What is tested and what is not" in `docs/running.md`.
