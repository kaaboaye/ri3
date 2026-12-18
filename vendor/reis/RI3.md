# reis 0.7.1, patched for ri3

[reis](https://github.com/ids1024/reis) (MIT, see `LICENSE`) as published on crates.io as 0.7.1, with changes ri3 needs
for its EIS server (the `RemoteDesktop` and `InputCapture` portals). The root `Cargo.toml` puts it in place of the
crates.io release through `[patch.crates-io]`, for ri3 and for smithay alike. `ri3.patch` is the whole change against
the published crate; everything it touches is marked `ri3 patch`.

Left out of the published crate, as nothing here builds them: `examples/`, the dev-dependencies and `[[example]]`
targets in `Cargo.toml`, `.github/`, `Cargo.lock`, `Cargo.toml.orig` and the two helper scripts.

## The changes

An ei client (an app that was given a portal's EIS socket) must not be able to make ri3 run out of file descriptors or
memory, or stop its event loop. Upstream, a server lets a client do all three:

- `Backend::read()` reads with `recvmsg` until `EAGAIN`, and keeps every file descriptor that comes with the bytes in a
  queue no ei request ever takes from (no request from a client carries one). A client could send the same descriptor
  again and again until ri3 hit its limit, and a client writing without pause kept ri3 in that loop, buffering without
  end.
- Requests with a timestamp (motion, keys, buttons, …) wait in their device's queue for the device's `ei_device.frame`,
  without a limit: a client that never sends a frame makes the queue grow for as long as it is connected.
- What the server sends waits in the write buffer for as long as the client does not read it, without a limit (an
  `InputCapture` receiver gets every captured input event; any client can ask for answers with `ei_connection.sync`).
- The descriptors it sends (one with each keymap) wait in a queue of their own beside those bytes, also without a
  limit, each a duplicate the server holds; and when a duplicate cannot be made (`EMFILE`), `Arg::write` panics.
- The server's handshake takes any version a client names: `ei_handshake.handshake_version` other than the 1 it
  offered, and version 0 of an interface, which does not exist.

The patch changes only the server side (`client == false`), but for the panic, which it removes on both sides; the
client side (`ei`, used by ri3's test clients, which get the keymap as a descriptor) is otherwise unchanged:

- `read()` reads with `util::recv_without_fds`: a `recvmsg` with no room for control messages, so the kernel closes any
  descriptors the client attached instead of giving them to ri3, and sets `MSG_CTRUNC`. `read()` then returns
  `InvalidData` ("ei client sent file descriptors"). As the check is part of the call that takes the bytes, no later
  write of the client can slip by it.
- `read()` makes at most `SERVER_MAX_READS` (16) reads of 2 KiB per call and leaves the rest in the socket.
  `calloop::EisRequestSource` polls level-triggered, so it is called again for it in the next round of the event loop.
- `EisRequestConverter` takes at most `MAX_PENDING_REQUESTS` (512) requests per device that wait for a frame. One more,
  and `handle_request()` returns `RequestError::TooManyPendingRequests` (a new variant).
- `Backend::request()` keeps at most `SERVER_MAX_UNSENT` (4 MiB) unsent. One byte more, and the server gives up on
  the client (`Backend::give_up`): it drops what it had, sends nothing more and shuts the socket for reading, which
  wakes whoever polls it; the next `read()` returns an error of kind `Other` ("ei client does not read what it is
  sent").
- It keeps at most `SERVER_MAX_UNSENT_FDS` (8) descriptors unsent, checked before it duplicates one; a message that
  would need more makes it give up the same way ("ei client does not read the file descriptors it is sent").
- `Arg::write` returns an error instead of panicking when it cannot duplicate a descriptor; `request()` then gives up
  too ("cannot duplicate a file descriptor for the ei peer"), on either side, as the message cannot go out whole.
- `EisHandshaker` turns down `handshake_version` other than 1 and `interface_version` 0 with the new
  `HandshakeError::InvalidVersion`; versions above the server's are still lowered to it, as the protocol says.

Each of these errors makes `EisRequestSource` disconnect the client (in the handshake: drop it), as for any read or
protocol error, and ri3 then forgets it (and ends an `InputCapture` capture it was receiving).

## Moving to a newer reis

Unpack the new release over this directory (keeping this file, `ri3.patch` and the header of `Cargo.toml`), apply
`ri3.patch` (`patch -p1 < ri3.patch`, fixing by hand what moved), remove what is listed above as left out, write the new
`ri3.patch` (a diff against the unpacked release), and run all checks. Drop a part of the patch once upstream does the
same (refuses a client's descriptors, bounds reads per call, the requests waiting for a frame, the unsent bytes and
descriptors, does not panic on a failed duplicate, checks handshake versions), and this directory with the
`[patch.crates-io]` entry once nothing is left.
