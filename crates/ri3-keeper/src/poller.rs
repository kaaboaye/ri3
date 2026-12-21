//! Waits for the keeper's file descriptors with epoll.
//!
//! Each turn the keeper says what it wants to hear about ([`Poller::watch`]) as it did for `ppoll`, but only what
//! changed since the turn before goes to the kernel. `ppoll` made the kernel look at every socket of every client at
//! each event, a third of the keeper's work while the mouse moved (every motion passes through it); a wait on epoll
//! costs what happened, not what is open. A turn that knows nothing changed (one that passed a client's messages) does
//! not say it all again either, and waits for what epoll has ([`Poller::wait_again`]): listing every client's sockets
//! and comparing them with the last turn's was most of the keeper's own work for a picture of a video.
//!
//! A key names one file descriptor for as long as it is open. A socket that takes the place of another one gets a new
//! key (`Client::links`, `Compositor::serial`), so that a new socket which gets the number of a closed one is not taken
//! for the one epoll already has.

use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::time::Duration;

use rustix::buffer::spare_capacity;
use rustix::event::Timespec;
use rustix::event::epoll::{self, CreateFlags, Event, EventData, EventFlags};
use rustix::io::Errno;

/// How often descriptors that epoll refused are looked at anyway.
const REFUSED: Duration = Duration::from_millis(10);

struct Watched<K, S> {
    key: K,
    fd: RawFd,
    read: bool,
    write: bool,
    /// What happened when the descriptor can be read, has hung up or failed; and when it can be written to, if that
    /// means something else.
    sources: (S, Option<S>),
    /// Its data in epoll, never the same twice; 0 while epoll does not have it.
    number: u64,
}

pub struct Poller<K, S> {
    epoll: OwnedFd,
    /// What epoll has, by key.
    watched: Vec<Watched<K, S>>,
    /// What the next wait is for.
    wanted: Vec<Watched<K, S>>,
    events: Vec<Event>,
    numbers: u64,
    /// epoll reported a descriptor nobody watches any more: it was closed while a copy of it stayed open, which keeps it
    /// in epoll. The next wait starts with a new epoll.
    stale: bool,
    /// epoll refused to watch a descriptor (it never has so far): said once.
    complained: bool,
    /// epoll refused a descriptor of the last turn that told it what changed.
    refused: bool,
}

impl<K: Ord + Copy, S: Copy> Poller<K, S> {
    pub fn new() -> rustix::io::Result<Self> {
        Ok(Poller {
            epoll: epoll::create(CreateFlags::CLOEXEC)?,
            watched: Vec::new(),
            wanted: Vec::new(),
            events: Vec::with_capacity(64),
            numbers: 0,
            stale: false,
            complained: false,
            refused: false,
        })
    }

    /// Whether the next wait has to start with a new epoll (see `stale`), so with all descriptors watched again.
    pub fn is_stale(&self) -> bool {
        self.stale
    }

    /// Watches `fd` in the next wait: whether it can be read (`read`) or written to (`write`), and that it hung up or
    /// failed, which is always reported. `sources` say what that means: the first anything, the second (if any) that
    /// it can be written to. Each key once a turn, and `fd` has to stay open until the wait.
    pub fn watch(&mut self, key: K, fd: BorrowedFd<'_>, read: bool, write: bool, sources: (S, Option<S>)) {
        self.wanted.push(Watched { key, fd: fd.as_raw_fd(), read, write, sources, number: 0 });
    }

    /// Waits at most `timeout` for what was watched this turn, and adds what happened to `happened`.
    pub fn wait(&mut self, timeout: Option<Duration>, happened: &mut Vec<S>) -> rustix::io::Result<()> {
        self.refused = self.update();
        self.wait_again(timeout, happened)
    }

    /// The same, for what was watched the turn before: for a turn that knows nothing changed (no descriptor came or
    /// went, nor what it is watched for or what it means) and watched nothing. It costs what happened, not what is open.
    pub fn wait_again(&mut self, timeout: Option<Duration>, happened: &mut Vec<S>) -> rustix::io::Result<()> {
        debug_assert!(self.wanted.is_empty() && !self.stale);
        let timeout = if self.refused { Some(timeout.map_or(REFUSED, |t| t.min(REFUSED))) } else { timeout };
        let timeout = timeout.map(|t| Timespec { tv_sec: t.as_secs() as i64, tv_nsec: t.subsec_nanos().into() });
        self.events.clear();
        match epoll::wait(&self.epoll, spare_capacity(&mut self.events), timeout.as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(err) => return Err(err),
        }
        for event in &self.events {
            let (flags, number) = (event.flags, event.data.u64());
            let Some(watched) = self.watched.iter().find(|w| w.number == number) else {
                self.stale = true;
                continue;
            };
            match watched.sources {
                (only, None) => happened.push(only),
                (read, Some(write)) => {
                    let broken = flags.intersects(EventFlags::HUP | EventFlags::ERR);
                    if broken || flags.contains(EventFlags::IN) {
                        happened.push(read);
                    }
                    if broken || flags.contains(EventFlags::OUT) {
                        happened.push(write);
                    }
                }
            }
        }
        if self.refused {
            happened.extend(self.watched.iter().filter(|w| w.number == 0).flat_map(|w| [Some(w.sources.0), w.sources.1]).flatten());
        }
        Ok(())
    }

    /// Whether what was watched this turn is what was watched the turn before: what [`Poller::wait_again`] needs.
    pub fn watches_the_same(&mut self) -> bool
    where
        S: PartialEq,
    {
        self.wanted.sort_unstable_by_key(|w| w.key);
        let same = |(a, b): (&Watched<K, S>, &Watched<K, S>)| {
            (a.key, a.fd, a.read, a.write) == (b.key, b.fd, b.read, b.write) && a.sources == b.sources
        };
        self.wanted.len() == self.watched.len() && self.wanted.iter().zip(&self.watched).all(same)
    }

    /// Tells epoll what changed since the last wait. Returns whether it refused something.
    fn update(&mut self) -> bool {
        if std::mem::take(&mut self.stale)
            && let Ok(epoll) = epoll::create(CreateFlags::CLOEXEC)
        {
            self.epoll = epoll;
            self.watched.clear();
        }
        // Both by key, and mostly the same: each is looked up in the other by walking both once.
        if !self.wanted.is_sorted_by_key(|w| w.key) {
            self.wanted.sort_unstable_by_key(|w| w.key);
        }
        // What went away first: a new descriptor may have the number of one that was closed.
        let mut at = 0;
        for old in &self.watched {
            let new = same_key(&self.wanted, &mut at, old.key);
            if old.number != 0 && new.is_none_or(|new| new.fd != old.fd) {
                // The descriptor may be closed already, which took it out of epoll.
                // Safety: only a number for the kernel, which checks it.
                unsafe { libc::epoll_ctl(self.epoll.as_raw_fd(), libc::EPOLL_CTL_DEL, old.fd, std::ptr::null_mut()) };
            }
        }
        let mut refused = false;
        let mut at = 0;
        for new in &mut self.wanted {
            let flags = interest(new.read, new.write);
            // Safety: the caller keeps it open until the wait.
            let fd = unsafe { BorrowedFd::borrow_raw(new.fd) };
            match same_key(&self.watched, &mut at, new.key).filter(|old| old.fd == new.fd && old.number != 0) {
                Some(old) => {
                    new.number = old.number;
                    if (old.read, old.write) != (new.read, new.write) && epoll::modify(&self.epoll, fd, EventData::new_u64(new.number), flags).is_err() {
                        new.number = 0;
                    }
                }
                None => {
                    self.numbers += 1;
                    new.number = self.numbers;
                    let data = EventData::new_u64(new.number);
                    let result = match epoll::add(&self.epoll, fd, data, flags) {
                        Err(Errno::EXIST) => epoll::modify(&self.epoll, fd, data, flags),
                        result => result,
                    };
                    if let Err(err) = result {
                        if !std::mem::replace(&mut self.complained, true) {
                            crate::log(&format!("epoll does not watch a file descriptor, it is looked at every {REFUSED:?}: {err}"));
                        }
                        new.number = 0;
                    }
                }
            }
            refused |= new.number == 0;
        }
        std::mem::swap(&mut self.watched, &mut self.wanted);
        self.wanted.clear();
        refused
    }
}

/// The entry of `list` (sorted by key) with `key`, looking from `at` on, where the search for a smaller key ended; for
/// keys in order.
fn same_key<'a, K: Ord + Copy, S>(list: &'a [Watched<K, S>], at: &mut usize, key: K) -> Option<&'a Watched<K, S>> {
    while list.get(*at).is_some_and(|w| w.key < key) {
        *at += 1;
    }
    list.get(*at).filter(|w| w.key == key)
}

fn interest(read: bool, write: bool) -> EventFlags {
    let mut flags = EventFlags::empty();
    flags.set(EventFlags::IN, read);
    flags.set(EventFlags::OUT, write);
    flags
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    use super::*;

    fn wait(poller: &mut Poller<u32, &'static str>, watch: &[(u32, &UnixStream, bool, bool)]) -> Vec<&'static str> {
        const NAMES: [&str; 4] = ["a", "b", "c", "d"];
        for (key, socket, read, write) in watch {
            poller.watch(*key, socket.as_fd(), *read, *write, (NAMES[*key as usize], None));
        }
        let mut happened = Vec::new();
        poller.wait(Some(Duration::ZERO), &mut happened).unwrap();
        happened.sort_unstable();
        happened
    }

    #[test]
    fn only_what_happened_is_reported() {
        let mut poller = Poller::new().unwrap();
        let (a, mut a_peer) = UnixStream::pair().unwrap();
        let (b, _b_peer) = UnixStream::pair().unwrap();
        assert!(wait(&mut poller, &[(0, &a, true, false), (1, &b, true, false)]).is_empty());
        a_peer.write_all(b"x").unwrap();
        assert_eq!(wait(&mut poller, &[(0, &a, true, false), (1, &b, true, false)]), ["a"]);
        // Not read: said again.
        assert_eq!(wait(&mut poller, &[(0, &a, true, false), (1, &b, true, false)]), ["a"]);
        // Not watched for reading any more.
        assert!(wait(&mut poller, &[(0, &a, false, false), (1, &b, true, false)]).is_empty());
        assert_eq!(wait(&mut poller, &[(0, &a, false, true), (1, &b, false, true)]), ["a", "b"]);
        // Not watched at all.
        assert!(wait(&mut poller, &[]).is_empty());
        assert_eq!(wait(&mut poller, &[(1, &b, true, false), (0, &a, true, false)]), ["a"]);
    }

    #[test]
    fn a_hangup_is_reported_without_interest() {
        let mut poller = Poller::new().unwrap();
        let (a, a_peer) = UnixStream::pair().unwrap();
        assert!(wait(&mut poller, &[(0, &a, false, false)]).is_empty());
        drop(a_peer);
        assert_eq!(wait(&mut poller, &[(0, &a, false, false)]), ["a"]);
    }

    #[test]
    fn a_new_socket_with_the_number_of_a_closed_one_is_watched() {
        let mut poller = Poller::new().unwrap();
        let (a, _a_peer) = UnixStream::pair().unwrap();
        assert!(wait(&mut poller, &[(0, &a, true, false)]).is_empty());
        // `a` closed and another socket with its number, without a moment in which another thread could take it.
        let (b, mut writer) = UnixStream::pair().unwrap();
        let mut number: OwnedFd = a.into();
        rustix::io::dup2(&b, &mut number).unwrap();
        let b_there = UnixStream::from(number);
        writer.write_all(b"x").unwrap();
        assert_eq!(wait(&mut poller, &[(1, &b_there, true, false)]), ["b"]);
        drop(b);
    }

    #[test]
    fn a_closed_copy_kept_open_elsewhere_starts_a_new_epoll() {
        let mut poller = Poller::new().unwrap();
        let (a, mut a_peer) = UnixStream::pair().unwrap();
        let copy = a.try_clone().unwrap();
        assert!(wait(&mut poller, &[(0, &a, true, false)]).is_empty());
        drop(a);
        a_peer.write_all(b"x").unwrap();
        // epoll still has the file through `copy`, under a number nobody watches.
        let (b, _b_peer) = UnixStream::pair().unwrap();
        assert!(wait(&mut poller, &[(1, &b, true, false)]).is_empty());
        assert!(poller.stale);
        assert!(wait(&mut poller, &[(1, &b, true, false)]).is_empty());
        assert!(!poller.stale);
        drop(copy);
    }

    #[test]
    fn writing_can_mean_something_else() {
        let mut poller: Poller<u32, &str> = Poller::new().unwrap();
        let (a, mut a_peer) = UnixStream::pair().unwrap();
        let mut happened = Vec::new();
        poller.watch(0, a.as_fd(), true, true, ("read", Some("write")));
        poller.wait(Some(Duration::ZERO), &mut happened).unwrap();
        assert_eq!(happened, ["write"]);
        a_peer.write_all(b"x").unwrap();
        happened.clear();
        poller.watch(0, a.as_fd(), true, false, ("read", Some("write")));
        poller.wait(Some(Duration::ZERO), &mut happened).unwrap();
        assert_eq!(happened, ["read"]);
    }

    #[test]
    fn waiting_again_watches_what_was_watched() {
        let mut poller: Poller<u32, &str> = Poller::new().unwrap();
        let (a, mut a_peer) = UnixStream::pair().unwrap();
        let (b, _b_peer) = UnixStream::pair().unwrap();
        assert!(wait(&mut poller, &[(0, &a, true, false), (1, &b, false, true)]) == ["b"]);
        let mut happened = Vec::new();
        poller.wait_again(Some(Duration::ZERO), &mut happened).unwrap();
        assert_eq!(happened, ["b"], "still for writing");
        a_peer.write_all(b"x").unwrap();
        happened.clear();
        poller.wait_again(Some(Duration::ZERO), &mut happened).unwrap();
        happened.sort_unstable();
        assert_eq!(happened, ["a", "b"]);
        // The same once more is the same, in any order; anything else is not.
        for (key, socket, read, write) in [(1, &b, false, true), (0, &a, true, false)] {
            poller.watch(key, socket.as_fd(), read, write, (["a", "b"][key as usize], None));
        }
        assert!(poller.watches_the_same());
        poller.wait(Some(Duration::ZERO), &mut Vec::new()).unwrap();
        poller.watch(0, a.as_fd(), true, false, ("a", None));
        poller.watch(1, b.as_fd(), true, true, ("b", None));
        assert!(!poller.watches_the_same());
        poller.wait(Some(Duration::ZERO), &mut Vec::new()).unwrap();
        poller.watch(0, a.as_fd(), true, false, ("a", None));
        assert!(!poller.watches_the_same());
    }
}
