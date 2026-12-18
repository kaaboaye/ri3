# reis 0.7.1, patched for ri3

[reis](https://github.com/ids1024/reis) (MIT, see `LICENSE`) as published on crates.io as 0.7.1, with one change ri3
needs for its EIS server (the `RemoteDesktop` and `InputCapture` portals). The root `Cargo.toml` puts it in place of the
crates.io release through `[patch.crates-io]`, for ri3 and for smithay alike. `ri3.patch` is the whole change against
the published crate; everything it touches is marked `ri3 patch`.

Left out of the published crate, as nothing here builds them: `examples/`, the dev-dependencies and `[[example]]`
targets in `Cargo.toml`, `.github/`, `Cargo.lock`, `Cargo.toml.orig` and the two helper scripts.

## The change

An ei client (an app that was given a portal's EIS socket) must not be able to make ri3 run out of file descriptors or
stop its event loop. Upstream, the server side of `Backend::read()` reads with `recvmsg` until `EAGAIN`, and keeps every
file descriptor that comes with the bytes in a queue no ei request ever takes from (no request from a client carries
one). A client could send the same descriptor again and again until ri3 hit its limit, and a client writing without
pause kept ri3 in that loop, buffering without end.

On the server side (`client == false`) the patch:

- reads with `util::recv_without_fds`: a `recvmsg` with no room for control messages, so the kernel closes any
  descriptors the client attached instead of giving them to ri3, and sets `MSG_CTRUNC`. `read()` then returns
  `InvalidData` ("ei client sent file descriptors"), and `calloop::EisRequestSource` disconnects the client with a
  protocol error, as for any read error. As the check is part of the call that takes the bytes, no later write of the
  client can slip by it;
- makes at most `SERVER_MAX_READS` (16) reads of 2 KiB per `read()` and leaves the rest in the socket.
  `EisRequestSource` polls level-triggered, so it is called again for it in the next round of the event loop.

The client side (`ei`, used by ri3's test clients) is unchanged: there the server sends the keymap as a descriptor.

## Moving to a newer reis

Unpack the new release over this directory (keeping this file, `ri3.patch` and the header of `Cargo.toml`), apply
`ri3.patch` (`patch -p1 < ri3.patch`, fixing by hand what moved), remove what is listed above as left out, write the new
`ri3.patch` (a diff against the unpacked release), and run all checks. If upstream reads without keeping a client's
descriptors and with a bound per call, drop this directory and the `[patch.crates-io]` entry instead.
