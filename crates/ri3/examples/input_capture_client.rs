//! An InputCapture portal client for end-to-end tests. Talks to the *frontend* portal
//! (`org.freedesktop.portal.InputCapture` on `org.freedesktop.portal.Desktop`, v2) and receives captured input over
//! EIS (`ConnectToEIS`).
//!
//!     input_capture_client [--app ID] [--capabilities N] [--persist-mode N] [--restore-token T]
//!
//! Prints `started capabilities=N restore_token=T` once `Start` succeeds (or `refused CODE` and exits 1).
//! Background threads print portal signals (`activated`, `deactivated`, `disabled`, `zones_changed`, `closed`) and
//! received EIS events (`ei_keymap`, `ei_start_emulating`, `ei_stop_emulating`, `ei_key`, `ei_motion`, `ei_button`,
//! `ei_scroll`, `ei_disconnected`).
//!
//! Besides the portal calls, stdin takes `barriers_many ZONE_SET N` (N barriers on the right edge of a 1280x720
//! output, prints `barriers failed_count=K` or `barriers_error E`), `eis_stall` (stop reading the EIS socket, prints `stalled`), `eis_resume`
//! (read it again), `eis_rebind N` (bind the seat N times, with and without the keyboard by turns) and `eis_sync N` (send N `ei_connection.sync` requests as fast as the socket takes them, prints
//! `eis_sync_sent K`, those that went out before ri3 hung up).

#[path = "common/portal.rs"]
mod portal;

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::os::unix::net::UnixStream;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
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
use reis::PendingRequestResult;
use reis::event::{Connection as EiConnection, DeviceCapability, EiEvent, EiEventConverter, Seat};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

const IC: &str = "org.freedesktop.portal.InputCapture";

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
    capabilities: u32,
    persist_mode: u32,
    restore_token: Option<String>,
}

fn parse_args() -> Options {
    let mut o = Options { app_id: None, capabilities: 3, persist_mode: 0, restore_token: None };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().expect("missing value");
        match a.as_str() {
            "--app" => o.app_id = Some(val()),
            "--capabilities" => o.capabilities = val().parse().unwrap(),
            "--persist-mode" => o.persist_mode = val().parse().unwrap(),
            "--restore-token" => o.restore_token = Some(val()),
            _ => panic!("unknown argument {a}"),
        }
    }
    o
}

/// The client end of an EIS receiver connection, read by a thread of its own.
struct EisReceiver {
    stream: UnixStream,
    /// While set, the thread reads nothing from the socket: what ri3 sends piles up.
    stall: Arc<AtomicBool>,
    connection: Arc<Mutex<Option<EiConnection>>>,
    seat: Arc<Mutex<Option<Seat>>>,
}

fn connect_eis_receiver(fd: std::os::fd::OwnedFd, bind_caps: BitFlags<DeviceCapability>, expected_devices: u32) -> EisReceiver {
    let stream = UnixStream::from(fd);
    let handle = stream.try_clone().expect("clone EIS stream");
    let stall = Arc::new(AtomicBool::new(false));
    let connection = Arc::new(Mutex::new(None));
    let seat = Arc::new(Mutex::new(None));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (stall_bg, connection_bg, seat_bg) = (Arc::clone(&stall), Arc::clone(&connection), Arc::clone(&seat));
    std::thread::spawn(move || {
        let context = ei::Context::new(stream).expect("ei context");
        let resp = reis::handshake::ei_handshake_blocking(&context, "ri3-ic-test", ContextType::Receiver).expect("ei handshake");
        // reis' blocking event iterator reads on its own (also to answer syncs), so it cannot be paused: this loop can.
        let mut converter = EiEventConverter::new(&context, resp);
        let conn = converter.connection().clone();
        *connection_bg.lock().unwrap() = Some(conn.clone());
        let mut ready_tx = Some(ready_tx);
        let mut resumed = 0u32;
        loop {
            if stall_bg.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            let failed = context.read().is_err();
            while let Some(result) = context.pending_event() {
                match result {
                    PendingRequestResult::Request(event) => {
                        if converter.handle_event(event).is_err() {
                            say("ei_disconnected");
                            return;
                        }
                    }
                    PendingRequestResult::ParseError(_) => {
                        say("ei_disconnected");
                        return;
                    }
                    PendingRequestResult::InvalidObject(_) => {}
                }
            }
            while let Some(event) = converter.next_event() {
                match event {
                    EiEvent::SeatAdded(ev) => {
                        ev.seat.bind_capabilities(bind_caps);
                        let _ = conn.flush();
                        *seat_bg.lock().unwrap() = Some(ev.seat);
                    }
                    EiEvent::DeviceAdded(ev) => {
                        if let Some(km) = ev.device.keymap() {
                            say(&format!("ei_keymap size={}", km.size));
                        }
                    }
                    EiEvent::DeviceResumed(_) => {
                        resumed += 1;
                        if resumed >= expected_devices
                            && let Some(tx) = ready_tx.take()
                        {
                            let _ = tx.send(());
                        }
                    }
                    EiEvent::DeviceStartEmulating(ev) => {
                        say(&format!("ei_start_emulating seq={}", ev.sequence));
                    }
                    EiEvent::DeviceStopEmulating(_) => {
                        say("ei_stop_emulating");
                    }
                    EiEvent::KeyboardKey(ev) => {
                        let state = u32::from(ev.state == KeyState::Press);
                        say(&format!("ei_key {} {state}", ev.key));
                    }
                    EiEvent::PointerMotion(ev) => {
                        say(&format!("ei_motion {:.1} {:.1}", ev.dx, ev.dy));
                    }
                    EiEvent::Button(ev) => {
                        let state = u32::from(ev.state == ButtonState::Press);
                        say(&format!("ei_button {} {state}", ev.button));
                    }
                    EiEvent::ScrollDiscrete(ev) => {
                        say(&format!("ei_scroll_discrete {} {}", ev.discrete_dx, ev.discrete_dy));
                    }
                    EiEvent::ScrollDelta(ev) => {
                        say(&format!("ei_scroll {:.1} {:.1}", ev.dx, ev.dy));
                    }
                    EiEvent::Disconnected(_) => {
                        say("ei_disconnected");
                        return;
                    }
                    _ => {}
                }
            }
            if failed {
                say("ei_disconnected");
                return;
            }
            // The socket is non-blocking: look again shortly.
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    });
    let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(5));
    say("eis_ready");
    EisReceiver { stream: handle, stall, connection, seat }
}

/// Sends `n` `ei_connection.sync` requests, each of which ri3 answers, as fast as the socket takes them.
fn send_syncs(connection: &EiConnection, n: usize) -> usize {
    let mut sent = 0;
    while sent < n {
        for _ in 0..1000 {
            connection.connection().sync(1);
        }
        loop {
            match connection.flush() {
                Ok(()) => break,
                Err(rustix::io::Errno::AGAIN) => std::thread::sleep(std::time::Duration::from_micros(200)),
                Err(_) => return sent,
            }
        }
        sent += 1000;
    }
    sent
}

async fn run(o: Options) -> zbus::Result<u32> {
    let conn = Connection::session().await?;
    if let Some(app_id) = &o.app_id {
        register(&conn, app_id).await?;
    }

    // InputCapture v2: CreateSession2 returns session_handle directly in vardict.
    let results: Vardict = conn
        .call_method(
            Some(DEST),
            PATH,
            Some(IC),
            "CreateSession2",
            &(HashMap::from([("session_handle_token", variant("ic"))]),),
        )
        .await?
        .body()
        .deserialize()?;
    let session: OwnedObjectPath = results
        .get("session_handle")
        .and_then(|v| {
            OwnedObjectPath::try_from(v.try_clone().ok()?)
                .ok()
                .or_else(|| String::try_from(v.try_clone().ok()?).ok().and_then(|s| OwnedObjectPath::try_from(s).ok()))
        })
        .expect("session_handle");

    let portal_proxy = zbus::Proxy::new(&conn, DEST, PATH, IC).await?;
    let mut portal_signals = portal_proxy.receive_all_signals().await?;
    let session_proxy = zbus::Proxy::new(&conn, DEST, session.as_str(), "org.freedesktop.portal.Session").await?;
    let mut closed_signals = session_proxy.receive_signal("Closed").await?;

    let mut start_opts = HashMap::from([("handle_token", variant("start")), ("capabilities", variant(o.capabilities))]);
    if o.persist_mode != 0 {
        start_opts.insert("persist_mode", variant(o.persist_mode));
    }
    if let Some(token) = &o.restore_token {
        start_opts.insert("restore_token", variant(token.as_str()));
    }
    let (code, results) = request(&conn, IC, "Start", "start", (&session, "", start_opts)).await?;
    if code != 0 {
        say(&format!("refused {code}"));
        return Ok(code);
    }
    let caps: u32 = results.get("capabilities").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
    let token = results
        .get("restore_token")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        .unwrap_or_default();
    say(&format!("started capabilities={caps} restore_token={token} session={session}"));

    let (tx, mut rx) = mpsc::unbounded::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.unbounded_send(line).is_err() {
                break;
            }
        }
    });

    let mut seq = 0u32;
    let mut session_closed = false;
    let mut eis_handle: Option<EisReceiver> = None;
    let expected_devices = u32::from((caps & 1) != 0) + u32::from((caps & 2) != 0);
    loop {
        enum Next {
            Cmd(String),
            Signal(zbus::Message),
            Closed,
            Eof,
        }
        let next_ev = std::future::poll_fn(|cx| {
            if !session_closed && let Poll::Ready(Some(_)) = Pin::new(&mut closed_signals).poll_next(cx) {
                return Poll::Ready(Next::Closed);
            }
            if let Poll::Ready(Some(msg)) = Pin::new(&mut portal_signals).poll_next(cx) {
                return Poll::Ready(Next::Signal(msg));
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
            Next::Signal(msg) => {
                let member = msg.header().member().map(|m| m.as_str().to_string()).unwrap_or_default();
                if let Ok((s, opts)) = msg.body().deserialize::<(OwnedObjectPath, Vardict)>()
                    && s == session
                {
                    match member.as_str() {
                        "Activated" => {
                            let aid = opts.get("activation_id").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                            let bid = opts.get("barrier_id").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                            let pos: (f64, f64) = opts
                                .get("cursor_position")
                                .and_then(|v| Variant::try_from(v).ok()?.downcast().ok())
                                .unwrap_or((0.0, 0.0));
                            say(&format!("activated id={aid} barrier={bid} pos={:.1},{:.1}", pos.0, pos.1));
                        }
                        "Deactivated" => {
                            let aid = opts.get("activation_id").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                            say(&format!("deactivated id={aid}"));
                        }
                        "Disabled" => say("disabled"),
                        "ZonesChanged" => say("zones_changed"),
                        _ => {}
                    }
                }
                continue;
            }
            Next::Eof => break,
            Next::Cmd(line) => line,
        };
        let parts: Vec<&str> = line.split_whitespace().collect();
        seq += 1;
        match parts.as_slice() {
            ["zones"] => {
                let tok = format!("zones{seq}");
                let (code, res) = request(&conn, IC, "GetZones", &tok, (&session, HashMap::from([("handle_token", variant(tok.as_str()))]))).await?;
                if code != 0 {
                    say(&format!("zones_error {code}"));
                } else {
                    let zone_set = res.get("zone_set").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                    let zones: Vec<(u32, u32, i32, i32)> = res
                        .get("zones")
                        .and_then(|v| v.try_clone().ok()?.try_into().ok())
                        .unwrap_or_default();
                    let list: Vec<String> = zones.iter().map(|(w, h, x, y)| format!("{w}x{h}+{x}+{y}")).collect();
                    say(&format!("zones set={zone_set} list={}", list.join(",")));
                }
            }
            ["barriers", zone_set, rest @ ..] => {
                let zone_set: u32 = zone_set.parse().unwrap();
                let mut barriers: Vec<Vardict> = Vec::new();
                for spec in rest {
                    let (id, coords) = spec.split_once(':').unwrap();
                    let id: u32 = id.parse().unwrap();
                    let nums: Vec<i32> = coords.split(',').map(|n| n.parse().unwrap()).collect();
                    let pos = (nums[0], nums[1], nums[2], nums[3]);
                    barriers.push(HashMap::from([
                        ("barrier_id".to_string(), variant(id)),
                        ("position".to_string(), variant(pos)),
                    ]));
                }
                let tok = format!("bar{seq}");
                let (code, res) = request(
                    &conn,
                    IC,
                    "SetPointerBarriers",
                    &tok,
                    (&session, HashMap::from([("handle_token", variant(tok.as_str()))]), barriers, zone_set),
                )
                .await?;
                if code != 0 {
                    say(&format!("barriers_error {code}"));
                } else {
                    let failed: Vec<u32> = res
                        .get("failed_barriers")
                        .and_then(|v| v.try_clone().ok()?.try_into().ok())
                        .unwrap_or_default();
                    let list: Vec<String> = failed.iter().map(u32::to_string).collect();
                    say(&format!("barriers failed={}", list.join(",")));
                }
            }
            ["barriers_many", zone_set, n] => {
                // N barriers on the right edge of a 1280x720 output, ids 1 to N.
                let zone_set: u32 = zone_set.parse().unwrap();
                let n: u32 = n.parse().unwrap();
                let barriers: Vec<Vardict> = (1..=n)
                    .map(|id| {
                        HashMap::from([
                            ("barrier_id".to_string(), variant(id)),
                            ("position".to_string(), variant((1280i32, 0i32, 1280i32, 719i32))),
                        ])
                    })
                    .collect();
                let tok = format!("bar{seq}");
                let options = HashMap::from([("handle_token", variant(tok.as_str()))]);
                match request(&conn, IC, "SetPointerBarriers", &tok, (&session, options, barriers, zone_set)).await {
                    Ok((0, res)) => {
                        let failed: Vec<u32> = res
                            .get("failed_barriers")
                            .and_then(|v| v.try_clone().ok()?.try_into().ok())
                            .unwrap_or_default();
                        say(&format!("barriers failed_count={}", failed.len()));
                    }
                    Ok((code, _)) => say(&format!("barriers_error {code}")),
                    Err(err) => say(&format!("barriers_error {err}")),
                }
            }
            ["eis_connect"] => {
                let all_caps = BitFlags::from(DeviceCapability::Keyboard)
                    | DeviceCapability::Pointer
                    | DeviceCapability::Button
                    | DeviceCapability::Scroll;
                match conn.call_method(Some(DEST), PATH, Some(IC), "ConnectToEIS", &(&session, Vardict::new())).await {
                    Ok(reply) => match reply.body().deserialize::<zbus::OwnedFd>() {
                        Ok(fd) => eis_handle = Some(connect_eis_receiver(fd.into(), all_caps, expected_devices.max(1))),
                        Err(err) => say(&format!("eis_error {err}")),
                    },
                    Err(err) => say(&format!("eis_error {err}")),
                }
            }
            ["eis_connect_pointer_only"] => {
                let ptr_caps =
                    BitFlags::from(DeviceCapability::Pointer) | DeviceCapability::Button | DeviceCapability::Scroll;
                match conn.call_method(Some(DEST), PATH, Some(IC), "ConnectToEIS", &(&session, Vardict::new())).await {
                    Ok(reply) => match reply.body().deserialize::<zbus::OwnedFd>() {
                        Ok(fd) => eis_handle = Some(connect_eis_receiver(fd.into(), ptr_caps, 1)),
                        Err(err) => say(&format!("eis_error {err}")),
                    },
                    Err(err) => say(&format!("eis_error {err}")),
                }
            }
            ["eis_disconnect"] => {
                if let Some(receiver) = eis_handle.take() {
                    let _ = receiver.stream.shutdown(std::net::Shutdown::Both);
                }
                say("eis_closed");
            }
            ["eis_stall"] => {
                if let Some(receiver) = &eis_handle {
                    receiver.stall.store(true, Ordering::Relaxed);
                }
                say("stalled");
            }
            ["eis_resume"] => {
                if let Some(receiver) = &eis_handle {
                    receiver.stall.store(false, Ordering::Relaxed);
                }
                say("resumed");
            }
            ["eis_rebind", n] => {
                // Binds the seat N times, with and without the keyboard by turns.
                let n: usize = n.parse().unwrap();
                if let Some(receiver) = &eis_handle
                    && let (Some(seat), Some(conn)) =
                        (receiver.seat.lock().unwrap().clone(), receiver.connection.lock().unwrap().clone())
                {
                    let pointer = BitFlags::from(DeviceCapability::Pointer) | DeviceCapability::Button | DeviceCapability::Scroll;
                    for i in 0..n {
                        seat.bind_capabilities(if i % 2 == 0 { pointer } else { pointer | DeviceCapability::Keyboard });
                        let _ = conn.flush();
                    }
                }
                say("rebound");
            }
            ["eis_sync", n] => {
                let n: usize = n.parse().unwrap();
                let connection = eis_handle.as_ref().and_then(|r| r.connection.lock().unwrap().clone());
                // In a thread of its own, so that portal signals keep coming meanwhile.
                std::thread::spawn(move || {
                    let sent = connection.map_or(0, |c| send_syncs(&c, n));
                    say(&format!("eis_sync_sent {sent}"));
                });
            }
            ["enable"] => {
                conn.call_method(Some(DEST), PATH, Some(IC), "Enable", &(&session, Vardict::new())).await?;
                say("enabled");
            }
            ["disable"] => {
                conn.call_method(Some(DEST), PATH, Some(IC), "Disable", &(&session, Vardict::new())).await?;
                say("disabled_ok");
            }
            ["release", rest @ ..] => {
                let mut opts: Vardict = HashMap::new();
                if let Some(aid) = rest.first().and_then(|s| s.parse::<u32>().ok()) {
                    opts.insert("activation_id".into(), variant(aid));
                }
                if rest.len() >= 3
                    && let (Ok(x), Ok(y)) = (rest[1].parse::<f64>(), rest[2].parse::<f64>())
                {
                    opts.insert("cursor_position".into(), variant((x, y)));
                }
                conn.call_method(Some(DEST), PATH, Some(IC), "Release", &(&session, opts)).await?;
                say("released");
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
            eprintln!("input_capture_client: {err}");
            ExitCode::FAILURE
        }
    }
}
