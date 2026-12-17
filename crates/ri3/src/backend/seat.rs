//! Access to the GPUs and input devices: `ri3-session` holds the seat for ri3, so that the monitors keep their picture
//! and nothing typed gets lost while ri3 restarts. Without it, or under one from before it could do that, ri3 takes
//! the seat itself.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::rc::Rc;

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
    Kept(Rc<KeptSeat>),
}

/// Tells when another virtual terminal takes the seat, and when it is back.
pub enum SeatEvents {
    Own(LibSeatSessionNotifier),
    Kept(Rc<KeptSeat>, Channel<Event>),
}

/// The seat as `ri3-session` holds it.
pub struct KeptSeat {
    socket: OwnedFd,
    name: String,
    active: Cell<bool>,
    /// The keeper's numbers for open devices.
    devices: RefCell<HashMap<RawFd, u32>>,
    events: Sender<Event>,
    /// What input devices had to say since the previous ri3 ended.
    pub missed: RefCell<MissedInput>,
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
            active: Cell::new(false),
            devices: RefCell::default(),
            events: sender,
            missed: RefCell::default(),
        };
        match seat.ask(&ToSeat::Take) {
            Ok((FromSeat::Taken { active, name }, _)) => {
                seat.name = name;
                seat.active.set(active);
            }
            Ok(_) => return Err("ri3-session does not give the seat".into()),
            Err(err) => return Err(format!("ri3-session could not take over the seat through libseat ({err}). {advice}")),
        }
        let seat = Rc::new(seat);
        Ok((Seat::Kept(seat.clone()), SeatEvents::Kept(seat, receiver)))
    }

    /// The seat, if it outlives ri3.
    pub fn kept(&self) -> Option<&KeptSeat> {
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
        self.active.set(active);
        let _ = self.events.send(event);
    }

    fn open(&self, path: &Path) -> Result<OwnedFd, SeatError> {
        let name = path.to_str().ok_or(Errno::INVAL)?;
        let (FromSeat::Opened { id }, Some(device)) = self.ask(&ToSeat::Open { path: name.into() })? else {
            return Err(Errno::PROTO.into());
        };
        if name.starts_with("/dev/input/") {
            self.missed.borrow_mut().take_from(path, &device);
        }
        self.devices.borrow_mut().insert(device.as_raw_fd(), id);
        Ok(device)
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
                if let Some(id) = seat.devices.borrow_mut().remove(&device.as_fd().as_raw_fd()) {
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
            Seat::Kept(seat) => seat.active.get(),
        }
    }

    fn seat(&self) -> String {
        match self {
            Seat::Own(session) => session.seat(),
            Seat::Kept(seat) => seat.name.clone(),
        }
    }
}
