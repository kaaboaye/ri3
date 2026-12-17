//! Holds the seat for ri3: the right to use the GPUs and input devices, which logind (or seatd) gives to one program
//! of a login session.
//!
//! When that program lets go of the seat, the console comes back on the monitors; when the GPU is closed, its last
//! picture goes. So with the seat here, the monitors keep the picture and nothing typed gets lost while one ri3 takes
//! over from another. Should the keeper itself end, everything is given back as usual.

use std::cell::RefCell;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::rc::Rc;

use libseat::{Seat, SeatEvent};
use ri3_keeper::control::FromSeat;
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use crate::log;

pub struct SeatHolder {
    seat: Seat,
    events: Rc<RefCell<Vec<SeatEvent>>>,
    active: bool,
    devices: Vec<Device>,
    last_id: u32,
    /// The GPU connections of previous ri3s, which keep their last picture alive until there is another.
    pictures: Vec<OwnedFd>,
}

struct Device {
    id: u32,
    path: String,
    handle: libseat::Device,
    fd: OwnedFd,
    /// The running ri3 opened it. The others are left from the one before.
    in_use: bool,
}

impl Device {
    fn is_gpu(&self) -> bool {
        self.path.starts_with("/dev/dri/")
    }

    /// Whether the device is still there. Its name may belong to another one by now.
    fn is_connected(&self) -> bool {
        let mut polled = [PollFd::new(&self.fd, PollFlags::empty())];
        let gone = PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL;
        poll(&mut polled, Some(&Timespec::default())).is_ok() && !polled[0].revents().intersects(gone)
    }
}

impl SeatHolder {
    pub fn new() -> Result<SeatHolder, i32> {
        let events: Rc<RefCell<Vec<SeatEvent>>> = Rc::default();
        let queue = events.clone();
        let seat = Seat::open(move |_, event| queue.borrow_mut().push(event)).map_err(|err| err.0)?;
        let mut holder = SeatHolder { seat, events, active: false, devices: Vec::new(), last_id: 0, pictures: Vec::new() };
        // Whether it is active is known right away, in most cases.
        holder.dispatch();
        Ok(holder)
    }

    /// Readable when there is something to [`SeatHolder::dispatch`].
    pub fn fd(&mut self) -> Option<BorrowedFd<'_>> {
        self.seat.get_fd().ok()
    }

    pub fn state(&mut self) -> FromSeat {
        FromSeat::Taken { active: self.active, name: self.seat.name().to_string() }
    }

    /// Takes in what logind said. Returns what ri3 has to know.
    pub fn dispatch(&mut self) -> Vec<FromSeat> {
        if let Err(err) = self.seat.dispatch(0) {
            log(&format!("the seat does not answer: {err}"));
        }
        let mut news = Vec::new();
        for event in self.events.take() {
            match event {
                SeatEvent::Enable => {
                    self.active = true;
                    news.push(FromSeat::Resumed);
                }
                SeatEvent::Disable => {
                    self.active = false;
                    if let Err(err) = self.seat.disable() {
                        log(&format!("cannot pause the seat: {err}"));
                    }
                    // Input devices that were taken away never work again. The connections to GPUs do.
                    for device in self.devices.extract_if(.., |d| !d.is_gpu()).collect::<Vec<_>>() {
                        self.release(device);
                    }
                    news.push(FromSeat::Paused);
                }
            }
        }
        news
    }

    /// Opens a device for the running ri3.
    pub fn open(&mut self, path: &str) -> Result<(u32, &OwnedFd), i32> {
        if let Some(at) = self.devices.iter().position(|d| d.path == path) {
            let device = &mut self.devices[at];
            if !device.is_gpu() && !device.in_use && device.is_connected() {
                device.in_use = true;
                let device = &self.devices[at];
                return Ok((device.id, &device.fd));
            }
            // A GPU gets a new connection: the old one is full of things only the previous ri3 knew about.
            let device = self.devices.swap_remove(at);
            if device.is_gpu()
                && let Ok(picture) = device.fd.try_clone()
            {
                self.pictures.push(picture);
            }
            self.release(device);
        }
        let handle = self.seat.open_device(&path).map_err(|err| err.0)?;
        // Safety: libseat leaves it to us to close it.
        let fd = unsafe { OwnedFd::from_raw_fd(handle.as_fd().as_raw_fd()) };
        self.last_id += 1;
        self.devices.push(Device { id: self.last_id, path: path.into(), handle, fd, in_use: true });
        Ok((self.last_id, &self.devices[self.devices.len() - 1].fd))
    }

    pub fn close(&mut self, id: u32) {
        if let Some(at) = self.devices.iter().position(|d| d.id == id) {
            let device = self.devices.swap_remove(at);
            self.release(device);
        }
    }

    fn release(&mut self, device: Device) {
        if self.seat.close_device(device.handle).is_err() {
            log(&format!("{} is gone", device.path));
        }
        drop(device.fd);
    }

    pub fn switch_to(&mut self, terminal: i32) {
        if let Err(err) = self.seat.switch_session(terminal) {
            log(&format!("cannot switch to terminal {terminal}: {err}"));
        }
    }

    /// ri3 ended. Its devices wait for the next one.
    pub fn compositor_ended(&mut self) {
        self.devices.iter_mut().for_each(|d| d.in_use = false);
    }

    /// The next ri3 has what it needs.
    pub fn settled(&mut self) {
        self.pictures.clear();
        for device in self.devices.extract_if(.., |d| !d.in_use).collect::<Vec<_>>() {
            self.release(device);
        }
    }
}
