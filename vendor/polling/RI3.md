# polling 3.12.0, patched for ri3

[polling](https://github.com/smol-rs/polling) (MIT or Apache-2.0, see `LICENSE-MIT` and `LICENSE-APACHE`) as
published on crates.io as 3.12.0, with one change to how it waits on Linux. calloop waits through it, so the change
reaches ri3's event loop and every other calloop loop built here (ri3-bar, the agent tools). The root `Cargo.toml` puts
it in place of the crates.io release through `[patch.crates-io]`. `ri3.patch` is the whole change against the published
crate; everything it touches is marked `ri3 patch`.

Left out of the published crate, as nothing here builds them: `examples/`, `tests/`, the dev-dependencies and the
`[[example]]` and `[[test]]` targets in `Cargo.toml`, `CHANGELOG.md`, `Cargo.lock`, `Cargo.toml.orig`, `Cross.toml`
and `.cargo_vcs_info.json`.

## The change

An event loop waits once for every event it handles: ri3 waits about 1000 times a second while a mouse of 1000 Hz moves.
Upstream, each wait with a timeout (calloop has one whenever a timer is set, which in ri3 is nearly always) took four
system calls besides `epoll_pwait`, for a timeout finer than a millisecond: it set a timerfd (`timerfd_settime`) and
armed it again in epoll (`epoll_ctl`), and after the wait it read the notifier's eventfd and armed that again too
(`epoll_ctl`), whether it had been notified or not. In the efficiency suite's virtual machine, `timerfd_settime` alone
was 9 % of ri3's main thread while the mouse moved over a terminal.

- `Poller::wait_deadline` gives a timeout to `epoll_pwait2` (Linux 5.11), which takes it to the nanosecond, and
  touches the timerfd only on a kernel without it (`ENOSYS`, or `EPERM` from a seccomp filter that does not know it;
  remembered in `NO_PWAIT2`). A zero timeout or none at all goes to `epoll_pwait` as before. rustix calls
  `epoll_pwait2` only with its feature `linux_5_11`, which would then hold for every crate using rustix 1 here and has
  no fallback, so the patch calls it through `libc` (a new dependency on Linux, already part of every build here).
- The notifier is cleared and armed again only when the wait reported it: it is oneshot, so it stays armed until it
  is reported, and a notification after the wait is reported by the next one.

## Moving to a newer polling

Unpack the new release over this directory (keeping this file, `ri3.patch` and the header of `Cargo.toml`), apply
`ri3.patch` (`patch -p1 < ri3.patch`, fixing by hand what moved), remove what is listed above as left out, write the new
`ri3.patch` (a diff against the unpacked release), and run all checks. Drop the patch, this directory and the
`[patch.crates-io]` entry once upstream waits without the timerfd where it can.
