//! A RemoteDesktop portal client for end-to-end tests. Talks to the *frontend* portal
//! (`org.freedesktop.portal.RemoteDesktop` on `org.freedesktop.portal.Desktop`), optionally combined with
//! `org.freedesktop.portal.ScreenCast` and EIS (`ConnectToEIS`).
//!
//!     remote_desktop_client [--app ID] [--devices N] [--persist-mode N] [--restore-token T]
//!                           [--cast-types N] [--try-before-start]
//!
//! Prints `started devices=N streams=N1,N2 restore_token=T` once `Start` succeeds (or `refused CODE` and exits 1).
//! Reads commands from stdin:
//!   key CODE 1|0               NotifyKeyboardKeycode
//!   keysym SYM 1|0             NotifyKeyboardKeysym
//!   motion DX DY               NotifyPointerMotion
//!   motion_abs STREAM X Y      NotifyPointerMotionAbsolute
//!   button BTN 1|0             NotifyPointerButton
//!   scroll AXIS STEPS          NotifyPointerAxisDiscrete
//!   touch_down STREAM SLOT X Y NotifyTouchDown
//!   touch_up SLOT              NotifyTouchUp
//!   eis_connect                ConnectToEIS (Sender), bind seat, start emulating
//!   eis_key CODE 1|0           send key over EIS
//!   eis_motion DX DY           send relative motion over EIS
//!   eis_motion_abs X Y         send absolute motion over EIS
//!   eis_button BTN 1|0         send button over EIS
//!   eis_stop                   send stop_emulating over EIS
//!   eis_fds N                  N times, 5 ms apart: a frame, then at once a frame carrying 16 file descriptors
//!                              (SCM_RIGHTS) of a memfd named `ri3-e2e-eis-fd`; prints `eis_fds_sent K` (those sent
//!                              before ri3 hung up)
//!   eis_noframe N              send N relative motions over EIS and never a frame
//!   eis_flood MS               for MS milliseconds write motion and frame requests as fast as the socket takes them;
//!                              prints `eis_flood_done N` (requests written)
//!   quit                       close session and exit

#[path = "common/portal.rs"]
mod portal;

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::os::unix::net::UnixStream;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use futures_channel::mpsc;
use futures_core::Stream;
use portal::{DEST, PATH, Vardict, register, request};
use reis::ei;
use reis::ei::button::ButtonState;
use reis::ei::handshake::ContextType;
use reis::ei::keyboard::KeyState;
use reis::enumflags2::BitFlags;
use reis::event::{Connection as EiConnection, Device, DeviceCapability, EiEvent};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

const RD: &str = "org.freedesktop.portal.RemoteDesktop";
const SC: &str = "org.freedesktop.portal.ScreenCast";

fn variant<'a>(v: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(v.into()).unwrap()
}

fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

struct Options {
    app_id: Option<String>,
    devices: u32,
    persist_mode: u32,
    restore_token: Option<String>,
    cast_types: Option<u32>,
    try_before_start: bool,
}

fn parse_args() -> Options {
    let mut o = Options {
        app_id: None,
        devices: 7,
        persist_mode: 0,
        restore_token: None,
        cast_types: None,
        try_before_start: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().expect("missing value");
        match a.as_str() {
            "--app" => o.app_id = Some(val()),
            "--devices" => o.devices = val().parse().unwrap(),
            "--persist-mode" => o.persist_mode = val().parse().unwrap(),
            "--restore-token" => o.restore_token = Some(val()),
            "--cast-types" => o.cast_types = Some(val().parse().unwrap()),
            "--try-before-start" => o.try_before_start = true,
            _ => panic!("unknown argument {a}"),
        }
    }
    o
}

#[derive(Default)]
struct EisSenderState {
    /// The EIS socket itself, for writing what reis would not (file descriptors).
    raw: Option<UnixStream>,
    connection: Option<EiConnection>,
    keyboard: Option<Device>,
    pointer: Option<Device>,
    pointer_abs: Option<Device>,
    seq: u32,
}

fn connect_eis_sender(fd: std::os::fd::OwnedFd) -> Arc<Mutex<EisSenderState>> {
    let state = Arc::new(Mutex::new(EisSenderState::default()));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let state_bg = Arc::clone(&state);
    std::thread::spawn(move || {
        let stream = UnixStream::from(fd);
        state_bg.lock().unwrap().raw = stream.try_clone().ok();
        let context = ei::Context::new(stream).expect("ei context");
        let (conn, events) = context.handshake_blocking("ri3-rd-test", ContextType::Sender).expect("ei handshake");
        state_bg.lock().unwrap().connection = Some(conn.clone());
        let mut ready_tx = Some(ready_tx);
        for event in events {
            let Ok(event) = event else {
                say("eis_disconnected");
                break;
            };
            match event {
                EiEvent::SeatAdded(ev) => {
                    let caps = BitFlags::from(DeviceCapability::Keyboard)
                        | DeviceCapability::Pointer
                        | DeviceCapability::PointerAbsolute
                        | DeviceCapability::Button
                        | DeviceCapability::Scroll
                        | DeviceCapability::Touch;
                    ev.seat.bind_capabilities(caps);
                    let _ = conn.flush();
                }
                EiEvent::DeviceAdded(ev) => {
                    let mut st = state_bg.lock().unwrap();
                    if ev.device.has_capability(DeviceCapability::Keyboard) {
                        st.keyboard = Some(ev.device.clone());
                    }
                    if ev.device.has_capability(DeviceCapability::Pointer) {
                        st.pointer = Some(ev.device.clone());
                    }
                    if ev.device.has_capability(DeviceCapability::PointerAbsolute) {
                        st.pointer_abs = Some(ev.device.clone());
                    }
                }
                EiEvent::DeviceResumed(ev) => {
                    let mut st = state_bg.lock().unwrap();
                    st.seq += 1;
                    ev.device.device().start_emulating(conn.serial(), st.seq);
                    let _ = conn.flush();
                    if st.keyboard.is_some() && st.pointer.is_some()
                        && let Some(tx) = ready_tx.take()
                    {
                        let _ = tx.send(());
                    }
                }
                EiEvent::Disconnected(_) => {
                    say("eis_disconnected");
                    break;
                }
                _ => {}
            }
        }
    });
    let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(5));
    let st = state.lock().unwrap();
    let mut devs = Vec::new();
    if st.keyboard.is_some() {
        devs.push("keyboard");
    }
    if st.pointer.is_some() {
        devs.push("pointer");
    }
    if st.pointer_abs.is_some() {
        devs.push("pointer_abs");
    }
    drop(st);
    say(&format!("eis_ready devices={}", devs.join(",")));
    state
}

/// Sends `n` times, 5 ms apart, a frame through reis and then, straight after, a frame of the pointer carrying 16
/// descriptors of one memfd (only once reis has written all it had, so that both stay whole messages also during
/// `eis_flood`). Prints `eis_fds_sent K`: how many of those went out before ri3 hung up.
fn send_fd_frames(state: Arc<Mutex<EisSenderState>>, n: usize) {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
    use std::os::fd::AsFd;

    let memfd = rustix::fs::memfd_create("ri3-e2e-eis-fd", rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
    let fds = [memfd.as_fd(); 16];
    let mut sent = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    'rounds: for _ in 0..n {
        let mut framed = false;
        loop {
            let st = state.lock().unwrap();
            let (Some(raw), Some(conn), Some(dev)) = (&st.raw, &st.connection, &st.pointer) else { break 'rounds };
            if !framed && let Some(ptr) = dev.interface::<ei::Pointer>() {
                ptr.motion_relative(1.0, 0.0);
                dev.device().frame(conn.serial(), 1);
                framed = true;
            }
            match conn.flush() {
                Ok(()) => {}
                Err(rustix::io::Errno::AGAIN) if std::time::Instant::now() < deadline => {
                    // The socket is full (`eis_flood`): try again as soon as ri3 has read some.
                    drop(st);
                    std::thread::sleep(std::time::Duration::from_micros(100));
                    continue;
                }
                Err(_) => break 'rounds,
            }
            // ei_device.frame (opcode 3): object id, length, opcode, last serial, timestamp.
            let mut frame = Vec::with_capacity(28);
            frame.extend(reis::Interface::as_object(dev.device()).id().to_ne_bytes());
            frame.extend(28u32.to_ne_bytes());
            frame.extend(3u32.to_ne_bytes());
            frame.extend(conn.serial().to_ne_bytes());
            frame.extend(1u64.to_ne_bytes());
            let mut space = vec![std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(fds.len()))];
            let mut ancillary = SendAncillaryBuffer::new(&mut space);
            ancillary.push(SendAncillaryMessage::ScmRights(&fds));
            match sendmsg(raw, &[std::io::IoSlice::new(&frame)], &mut ancillary, SendFlags::NOSIGNAL) {
                Ok(_) => sent += 1,
                Err(rustix::io::Errno::AGAIN) if std::time::Instant::now() < deadline => {
                    drop(st);
                    std::thread::sleep(std::time::Duration::from_micros(100));
                    continue;
                }
                Err(_) => break 'rounds,
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    say(&format!("eis_fds_sent {sent}"));
}

async fn run(o: Options) -> zbus::Result<u32> {
    let conn = Connection::session().await?;
    if let Some(app_id) = &o.app_id {
        register(&conn, app_id).await?;
    }
    let (code, results) = request(
        &conn,
        RD,
        "CreateSession",
        "create",
        (HashMap::from([("handle_token", variant("create")), ("session_handle_token", variant("rd"))]),),
    )
    .await?;
    if code != 0 {
        say(&format!("refused {code}"));
        return Ok(code);
    }
    let session_str: String = results
        .get("session_handle")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        .expect("session_handle");
    let session = OwnedObjectPath::try_from(session_str).unwrap();

    // Watch Session::Closed on the same async connection before blocking on stdin.
    let session_proxy = zbus::Proxy::new(&conn, DEST, session.as_str(), "org.freedesktop.portal.Session").await?;
    let mut closed = session_proxy.receive_signal("Closed").await?;

    let mut select = HashMap::from([("handle_token", variant("seldev")), ("types", variant(o.devices))]);
    if o.persist_mode != 0 {
        select.insert("persist_mode", variant(o.persist_mode));
    }
    if let Some(token) = &o.restore_token {
        select.insert("restore_token", variant(token.as_str()));
    }
    let (code, _) = request(&conn, RD, "SelectDevices", "seldev", (&session, select)).await?;
    if code != 0 {
        say(&format!("refused {code}"));
        return Ok(code);
    }

    if let Some(types) = o.cast_types {
        // For combined sessions, xdg-desktop-portal takes persist_mode/restore_token on SelectDevices only.
        let sc_opts = HashMap::from([
            ("handle_token", variant("selsrc")),
            ("types", variant(types)),
            ("multiple", variant(false)),
            ("cursor_mode", variant(1u32)),
        ]);
        let (code, _) = request(&conn, SC, "SelectSources", "selsrc", (&session, sc_opts)).await?;
        if code != 0 {
            say(&format!("refused {code}"));
            return Ok(code);
        }
    }

    if o.try_before_start {
        // Attempt to inject input before consent/Start completes (must be ignored/rejected).
        let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyKeyboardKeycode", &(&session, Vardict::new(), 30i32, 1u32)).await;
        let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyKeyboardKeycode", &(&session, Vardict::new(), 30i32, 0u32)).await;
        let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyPointerMotion", &(&session, Vardict::new(), 25.0f64, 25.0f64)).await;
        say("tried_before_start");
    }

    let (code, results) =
        request(&conn, RD, "Start", "start", (&session, "", HashMap::from([("handle_token", variant("start"))]))).await?;
    if code != 0 {
        say(&format!("refused {code}"));
        return Ok(code);
    }
    let devices: u32 = results.get("devices").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
    let streams: Vec<(u32, Vardict)> = results
        .get("streams")
        .and_then(|v| v.try_clone().ok()?.try_into().ok())
        .unwrap_or_default();
    let stream_ids: Vec<String> = streams.iter().map(|(id, _)| id.to_string()).collect();
    let token = results
        .get("restore_token")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        .unwrap_or_default();
    say(&format!("started devices={devices} streams={} restore_token={token} session={session}", stream_ids.join(",")));

    let (tx, mut rx) = mpsc::unbounded::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.unbounded_send(line).is_err() {
                break;
            }
        }
    });

    let mut eis: Option<Arc<Mutex<EisSenderState>>> = None;
    let mut session_closed = false;
    loop {
        enum Next {
            Cmd(String),
            Closed,
            Eof,
        }
        let next_ev = std::future::poll_fn(|cx| {
            if !session_closed && let Poll::Ready(Some(_)) = Pin::new(&mut closed).poll_next(cx) {
                return Poll::Ready(Next::Closed);
            }
            match Pin::new(&mut rx).poll_next(cx) {
                Poll::Ready(Some(line)) => Poll::Ready(Next::Cmd(line)),
                Poll::Ready(None) => Poll::Ready(Next::Eof),
                Poll::Pending => Poll::Pending,
            }
        })
        .await;
        let line = match next_ev {
            Next::Closed => {
                session_closed = true;
                say("closed");
                continue;
            }
            Next::Eof => break,
            Next::Cmd(line) => line,
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["key", code, state] => {
                let code: i32 = code.parse().unwrap();
                let state: u32 = state.parse().unwrap();
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyKeyboardKeycode", &(&session, Vardict::new(), code, state)).await;
                say("ok");
            }
            ["keysym", sym, state] => {
                let sym: i32 = sym.parse().unwrap();
                let state: u32 = state.parse().unwrap();
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyKeyboardKeysym", &(&session, Vardict::new(), sym, state)).await;
                say("ok");
            }
            ["motion", dx, dy] => {
                let (dx, dy): (f64, f64) = (dx.parse().unwrap(), dy.parse().unwrap());
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyPointerMotion", &(&session, Vardict::new(), dx, dy)).await;
                say("ok");
            }
            ["motion_abs", stream, x, y] => {
                let stream: u32 = stream.parse().unwrap();
                let (x, y): (f64, f64) = (x.parse().unwrap(), y.parse().unwrap());
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyPointerMotionAbsolute", &(&session, Vardict::new(), stream, x, y)).await;
                say("ok");
            }
            ["button", btn, state] => {
                let btn: i32 = btn.parse().unwrap();
                let state: u32 = state.parse().unwrap();
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyPointerButton", &(&session, Vardict::new(), btn, state)).await;
                say("ok");
            }
            ["scroll", axis, steps] => {
                let axis: u32 = axis.parse().unwrap();
                let steps: i32 = steps.parse().unwrap();
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyPointerAxisDiscrete", &(&session, Vardict::new(), axis, steps)).await;
                say("ok");
            }
            ["scroll_axis", dx, dy] => {
                let (dx, dy): (f64, f64) = (dx.parse().unwrap(), dy.parse().unwrap());
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyPointerAxis", &(&session, Vardict::new(), dx, dy)).await;
                say("ok");
            }
            ["touch_down", stream, slot, x, y] => {
                let stream: u32 = stream.parse().unwrap();
                let slot: u32 = slot.parse().unwrap();
                let (x, y): (f64, f64) = (x.parse().unwrap(), y.parse().unwrap());
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyTouchDown", &(&session, Vardict::new(), stream, slot, x, y)).await;
                say("ok");
            }
            ["touch_up", slot] => {
                let slot: u32 = slot.parse().unwrap();
                let _ = conn.call_method(Some(DEST), PATH, Some(RD), "NotifyTouchUp", &(&session, Vardict::new(), slot)).await;
                say("ok");
            }
            ["eis_connect"] => {
                match conn.call_method(Some(DEST), PATH, Some(RD), "ConnectToEIS", &(&session, Vardict::new())).await {
                    Ok(reply) => match reply.body().deserialize::<zbus::OwnedFd>() {
                        Ok(fd) => eis = Some(connect_eis_sender(fd.into())),
                        Err(err) => say(&format!("eis_error {err}")),
                    },
                    Err(err) => say(&format!("eis_error {err}")),
                }
            }
            ["eis_key", code, state] => {
                let code: u32 = code.parse().unwrap();
                let state = if *state == "1" { KeyState::Press } else { KeyState::Released };
                if let Some(st) = &eis {
                    let st = st.lock().unwrap();
                    if let (Some(conn), Some(dev)) = (&st.connection, &st.keyboard)
                        && let Some(kbd) = dev.interface::<ei::Keyboard>()
                    {
                        kbd.key(code, state);
                        dev.device().frame(conn.serial(), 1);
                        let _ = conn.flush();
                    }
                }
                say("ok");
            }
            ["eis_motion", dx, dy] => {
                let (dx, dy): (f32, f32) = (dx.parse().unwrap(), dy.parse().unwrap());
                if let Some(st) = &eis {
                    let st = st.lock().unwrap();
                    if let (Some(conn), Some(dev)) = (&st.connection, &st.pointer)
                        && let Some(ptr) = dev.interface::<ei::Pointer>()
                    {
                        ptr.motion_relative(dx, dy);
                        dev.device().frame(conn.serial(), 1);
                        let _ = conn.flush();
                    }
                }
                say("ok");
            }
            ["eis_motion_abs", x, y] => {
                let (x, y): (f32, f32) = (x.parse().unwrap(), y.parse().unwrap());
                if let Some(st) = &eis {
                    let st = st.lock().unwrap();
                    if let (Some(conn), Some(dev)) = (&st.connection, &st.pointer_abs)
                        && let Some(ptr) = dev.interface::<ei::PointerAbsolute>()
                    {
                        ptr.motion_absolute(x, y);
                        dev.device().frame(conn.serial(), 1);
                        let _ = conn.flush();
                    }
                }
                say("ok");
            }
            ["eis_button", btn, state] => {
                let btn: u32 = btn.parse().unwrap();
                let state = if *state == "1" { ButtonState::Press } else { ButtonState::Released };
                if let Some(st) = &eis {
                    let st = st.lock().unwrap();
                    if let (Some(conn), Some(dev)) = (&st.connection, &st.pointer)
                        && let Some(b) = dev.interface::<ei::Button>()
                    {
                        b.button(btn, state);
                        dev.device().frame(conn.serial(), 1);
                        let _ = conn.flush();
                    }
                }
                say("ok");
            }
            ["eis_stop"] => {
                if let Some(st) = &eis {
                    let st = st.lock().unwrap();
                    if let Some(conn) = &st.connection {
                        for dev in [&st.keyboard, &st.pointer, &st.pointer_abs].into_iter().flatten() {
                            dev.device().stop_emulating(conn.serial());
                        }
                        let _ = conn.flush();
                    }
                }
                say("ok");
            }
            ["eis_fds", n] => {
                let n: usize = n.parse().unwrap();
                match eis.clone() {
                    Some(st) => drop(std::thread::spawn(move || send_fd_frames(st, n))),
                    None => say("eis_fds_sent 0"),
                }
            }
            ["eis_noframe", n] => {
                let n: usize = n.parse().unwrap();
                if let Some(st) = &eis {
                    let st = st.lock().unwrap();
                    if let (Some(conn), Some(dev)) = (&st.connection, &st.pointer)
                        && let Some(ptr) = dev.interface::<ei::Pointer>()
                    {
                        for _ in 0..n {
                            ptr.motion_relative(1.0, 0.0);
                        }
                        for _ in 0..1000 {
                            match conn.flush() {
                                Err(rustix::io::Errno::AGAIN) => std::thread::sleep(std::time::Duration::from_millis(1)),
                                _ => break,
                            }
                        }
                    }
                }
                say("ok");
            }
            ["eis_flood", ms] => {
                let until = std::time::Instant::now() + std::time::Duration::from_millis(ms.parse().unwrap());
                let Some(st) = eis.clone() else {
                    say("eis_flood_done 0");
                    continue;
                };
                std::thread::spawn(move || {
                    let mut written = 0u64;
                    // New requests only once reis has written the last ones, so that nothing is left waiting in
                    // reis when the flood ends (later requests would wait behind it).
                    let mut unwritten = false;
                    let give_up = until + std::time::Duration::from_secs(5);
                    while (unwritten && std::time::Instant::now() < give_up) || std::time::Instant::now() < until {
                        let st = st.lock().unwrap();
                        let (Some(conn), Some(dev)) = (&st.connection, &st.pointer) else { break };
                        let Some(ptr) = dev.interface::<ei::Pointer>() else { break };
                        if !unwritten {
                            for _ in 0..256 {
                                ptr.motion_relative(0.0, 0.0);
                                dev.device().frame(conn.serial(), 1);
                            }
                            written += 512;
                        }
                        match conn.flush() {
                            Ok(()) => unwritten = false,
                            // The socket is full: ri3 reads what it takes per round of its loop.
                            Err(rustix::io::Errno::AGAIN) => {
                                unwritten = true;
                                drop(st);
                                std::thread::sleep(std::time::Duration::from_micros(100));
                            }
                            Err(_) => break,
                        }
                    }
                    say(&format!("eis_flood_done {written}"));
                });
            }
            ["quit"] => break,
            [] => {}
            _ => eprintln!("unknown command: {line}"),
        }
    }
    let _ = conn.call_method(Some(DEST), session.as_str(), Some("org.freedesktop.portal.Session"), "Close", &()).await;
    Ok(0)
}

fn main() -> ExitCode {
    match zbus::block_on(run(parse_args())) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("remote_desktop_client: {err}");
            ExitCode::FAILURE
        }
    }
}
