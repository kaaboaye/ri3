//! Access to the GPUs and input devices: `ri3-session` holds the seat for ri3, so that the monitors keep their picture
//! and nothing typed gets lost while ri3 restarts. Without it, or under one from before it could do that, ri3 takes
//! the seat itself.

use std::collections::HashMap;
use std::fmt;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

use ri3_keeper::control::{self, FromSeat, ToSeat};
use smithay::backend::session::libseat::{LibSeatSession, LibSeatSessionNotifier};
use smithay::backend::session::{AsErrno, Event, Session};
use smithay::reexports::calloop::channel::{self, Channel, Sender};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};
use smithay::reexports::rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::rustix::io::Errno;

use super::missed_input::MissedInput;
use crate::state::Ri3;

/// How long the keeper may take to answer. Opening some input devices takes it 50 ms.
const PATIENCE: Timespec = Timespec { tv_sec: 5, tv_nsec: 0 };

#[derive(Clone)]
pub enum Seat {
    Own(LibSeatSession),
    Kept(Arc<KeptSeat>),
}

/// Tells when another virtual terminal takes the seat, and when it is back.
pub enum SeatEvents {
    Own(LibSeatSessionNotifier),
    Kept(Arc<KeptSeat>, Channel<Event>),
}

/// The seat as `ri3-session` holds it. Its input devices are opened by a thread of their own (see
/// `Ri3::start_input`), so this is shared.
pub struct KeptSeat {
    socket: OwnedFd,
    name: String,
    active: AtomicBool,
    /// The keeper's numbers for open devices.
    devices: Mutex<HashMap<RawFd, u32>>,
    events: Mutex<Sender<Event>>,
    /// Held while a question waits for its answer, which only the one who asked may read.
    asking: Mutex<()>,
    /// What input devices had to say since the previous ri3 ended.
    missed: Mutex<MissedInput>,
    /// Devices are still opened for the first time, see [`KeptSeat::look_again`].
    recording_missed: AtomicBool,
}

#[derive(Debug)]
pub struct SeatError(i32);

impl fmt::Display for SeatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        std::io::Error::from_raw_os_error(self.0).fmt(f)
    }
}

impl AsErrno for SeatError {
    fn as_errno(&self) -> Option<i32> {
        Some(self.0)
    }
}

impl From<Errno> for SeatError {
    fn from(err: Errno) -> SeatError {
        SeatError(err.raw_os_error())
    }
}

impl Seat {
    /// Takes the seat, through the keeper if there is a connection to it.
    pub fn take(keeper: Option<OwnedFd>) -> Result<(Seat, SeatEvents), String> {
        let advice = "Run ri3 from a text console (VT) or a display manager, with systemd-logind or seatd running";
        let Some(socket) = keeper else {
            let (session, events) =
                LibSeatSession::new().map_err(|err| format!("could not take over the seat through libseat ({err}). {advice}"))?;
            return Ok((Seat::Own(session), SeatEvents::Own(events)));
        };
        let (sender, receiver) = channel::channel();
        let mut seat = KeptSeat {
            socket,
            name: String::new(),
            active: AtomicBool::new(false),
            devices: Mutex::default(),
            events: Mutex::new(sender),
            asking: Mutex::new(()),
            missed: Mutex::default(),
            recording_missed: AtomicBool::new(true),
        };
        match seat.ask(&ToSeat::Take) {
            Ok((FromSeat::Taken { active, name }, _)) => {
                seat.name = name;
                seat.active.store(active, Ordering::Relaxed);
            }
            Ok(_) => return Err("ri3-session does not give the seat".into()),
            Err(err) => return Err(format!("ri3-session could not take over the seat through libseat ({err}). {advice}")),
        }
        let seat = Arc::new(seat);
        Ok((Seat::Kept(seat.clone()), SeatEvents::Kept(seat, receiver)))
    }

    /// The seat, if it outlives ri3.
    pub fn kept(&self) -> Option<&Arc<KeptSeat>> {
        if let Seat::Kept(seat) = self { Some(seat) } else { None }
    }
}

impl SeatEvents {
    pub fn listen(self, loop_handle: &LoopHandle<'static, Ri3>) -> Result<(), Box<dyn std::error::Error>> {
        match self {
            SeatEvents::Own(notifier) => {
                loop_handle.insert_source(notifier, |event, _, state| state.handle_session_event(event)).map_err(|e| e.error)?;
            }
            SeatEvents::Kept(seat, events) => {
                let socket = seat.socket.try_clone()?;
                let source = Generic::new(socket, Interest::READ, Mode::Level);
                loop_handle.insert_source(source, move |_, _, _| {
                    Ok(if seat.read_events() { PostAction::Continue } else { PostAction::Remove })
                })?;
                let pass_on = |event, _: &mut (), state: &mut Ri3| {
                    if let channel::Event::Msg(event) = event {
                        state.handle_session_event(event);
                    }
                };
                loop_handle.insert_source(events, pass_on).map_err(|e| e.error)?;
            }
        }
        Ok(())
    }
}

impl KeptSeat {
    fn tell(&self, request: &ToSeat) {
        if let Err(err) = control::send(&self.socket, &request.encode(), None) {
            tracing::warn!(%err, "cannot reach ri3-session");
        }
    }

    /// Asks the keeper and waits for the answer.
    fn ask(&self, request: &ToSeat) -> Result<(FromSeat, Option<OwnedFd>), SeatError> {
        let _asking = self.asking.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        control::send(&self.socket, &request.encode(), None).map_err(|err| SeatError(err.raw_os_error()))?;
        loop {
            if !self.has_news(Some(&PATIENCE))? {
                return Err(Errno::TIMEDOUT.into());
            }
            let (answer, device) = self.receive()?;
            match answer {
                FromSeat::Paused | FromSeat::Resumed => self.note(&answer),
                FromSeat::Failed { error } => return Err(SeatError(error)),
                answer => return Ok((answer, device)),
            }
        }
    }

    fn receive(&self) -> Result<(FromSeat, Option<OwnedFd>), SeatError> {
        let (text, device) =
            control::receive(&self.socket).map_err(|err| SeatError(err.raw_os_error()))?.ok_or(Errno::PIPE)?;
        Ok((FromSeat::decode(&text).ok_or(Errno::PROTO)?, device))
    }

    fn has_news(&self, patience: Option<&Timespec>) -> Result<bool, SeatError> {
        Ok(poll(&mut [PollFd::new(&self.socket, PollFlags::IN)], patience)? > 0)
    }

    /// Takes in what the keeper says by itself. `false` when it is gone.
    fn read_events(&self) -> bool {
        // The thread that waits for an answer reads what comes before it itself, and the answer is its own.
        let _asking = match self.asking.try_lock() {
            Ok(asking) => asking,
            Err(TryLockError::Poisoned(asking)) => asking.into_inner(),
            Err(TryLockError::WouldBlock) => {
                // Until it has read it, there is something to read: let it.
                std::thread::yield_now();
                return true;
            }
        };
        // An answer somebody waited for may have been read along with them.
        while self.has_news(Some(&Timespec::default())).unwrap_or(false) {
            match self.receive() {
                Ok((event, _)) => self.note(&event),
                Err(_) => return false,
            }
        }
        true
    }

    fn note(&self, event: &FromSeat) {
        let (active, event) = match event {
            FromSeat::Paused => (false, Event::PauseSession),
            FromSeat::Resumed => (true, Event::ActivateSession),
            _ => return,
        };
        self.active.store(active, Ordering::Relaxed);
        let _ = self.events.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).send(event);
    }

    fn open(&self, path: &Path) -> Result<OwnedFd, SeatError> {
        let name = path.to_str().ok_or(Errno::INVAL)?;
        let (FromSeat::Opened { id }, Some(device)) = self.ask(&ToSeat::Open { path: name.into() })? else {
            return Err(Errno::PROTO.into());
        };
        if name.starts_with("/dev/input/") && self.recording_missed.load(Ordering::Relaxed) {
            self.missed().take_from(path, &device);
        }
        self.devices.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(device.as_raw_fd(), id);
        Ok(device)
    }

    /// Returns once the keeper has handled everything this ri3 said before: asks something without an effect, the seat's
    /// state (answered alike by the ri3-session of every version).
    pub fn heard_so_far(&self) {
        let _ = self.ask(&ToSeat::Take);
    }

    pub fn missed(&self) -> std::sync::MutexGuard<'_, MissedInput> {
        self.missed.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// [`MissedInput::look_again`], once libinput has the devices. What is opened later (a device plugged in, all of them
    /// after a switch of the console) is libinput's alone: nothing was missed there, and nobody would close a descriptor
    /// kept of it.
    #[must_use]
    pub fn look_again(&self) -> Vec<OwnedFd> {
        self.recording_missed.store(false, Ordering::Relaxed);
        self.missed().look_again()
    }

    /// The monitors show this ri3's picture: the keeper can forget about the one before.
    pub fn settled(&self) {
        self.tell(&ToSeat::Settled);
    }
}

impl Session for Seat {
    type Error = SeatError;

    fn open(&mut self, path: &Path, flags: OFlags) -> Result<OwnedFd, SeatError> {
        match self {
            Seat::Own(session) => session.open(path, flags).map_err(|err| SeatError(err.as_errno().unwrap_or(1))),
            Seat::Kept(seat) => seat.open(path),
        }
    }

    fn close(&mut self, device: OwnedFd) -> Result<(), SeatError> {
        match self {
            Seat::Own(session) => session.close(device).map_err(|err| SeatError(err.as_errno().unwrap_or(1))),
            Seat::Kept(seat) => {
                let id = seat.devices.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&device.as_fd().as_raw_fd());
                if let Some(id) = id {
                    seat.tell(&ToSeat::Close { id });
                }
                Ok(())
            }
        }
    }

    fn change_vt(&mut self, terminal: i32) -> Result<(), SeatError> {
        match self {
            Seat::Own(session) => session.change_vt(terminal).map_err(|err| SeatError(err.as_errno().unwrap_or(1))),
            Seat::Kept(seat) => {
                seat.tell(&ToSeat::SwitchTo { terminal });
                Ok(())
            }
        }
    }

    fn is_active(&self) -> bool {
        match self {
            Seat::Own(session) => session.is_active(),
            Seat::Kept(seat) => seat.active.load(Ordering::Relaxed),
        }
    }

    fn seat(&self) -> String {
        match self {
            Seat::Own(session) => session.seat(),
            Seat::Kept(seat) => seat.name.clone(),
        }
    }
}
