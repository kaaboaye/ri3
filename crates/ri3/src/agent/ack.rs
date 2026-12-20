//! Input that apps confirmed they took: the agent goes at their pace.
//!
//! What ri3 sends an app waits in the app's socket until it reads it. An app reads when its main loop gets around to
//! it, and GTK only when it has handled what it read before. ri3 cannot wait: once the socket and the little buffer
//! behind it are full, the app loses its connection (wayland-backend, like libwayland, ends a client it cannot write
//! to). A person cannot type fast enough for that, an agent can: a few hundred keys in a few milliseconds.
//!
//! So every app that got agent input is asked to confirm it, after it: `xdg_wm_base.ping` on Wayland, which the app
//! answers with `pong` once it has read everything before it, and `_NET_WM_PING` for X11 windows, which Xwayland
//! passes on. One question is out per app at a time; what comes meanwhile is asked about when the answer is there.
//! Replies to the agent's actions wait while an app that got their input has more than [`LIMIT`] input events it has
//! not confirmed, so the agent never runs ahead of the app by more than that. What is typed waits the same way.
//!
//! An app that ends (crashes, loses its connection) before it confirmed what it got leaves a note, `window_gone`: the
//! agent hears that instead of success, at the latest with its next input. One that ends within [`RECENT`] of the
//! agent's input without closing a window of its own since (GTK can answer before it handles the key it crashes on)
//! fails only what waits at the end of the batch: it may as well have been ended from outside. An app that quits
//! because of a key closes its windows first, and leaves no note, also where it never read the question. The note is
//! there in the turn of the event loop that takes the app's windows away, so an input action read in the same turn
//! hears of it (smithay tells of the app's `xdg_wm_base` going before it counts it as dead).
//!
//! X11: Xwayland reads ri3's Wayland events and the window manager's requests on two connections, so a `_NET_WM_PING`
//! may overtake the keys before it. An answer only confirms what came before the question before it, so X11 windows
//! are asked twice. Their apps never lose their connection for input (the X server keeps what they do not read), so
//! this is about knowing when they took it. Windows that do not speak `_NET_WM_PING` and apps without `xdg_wm_base`
//! (panels of their own) are not asked: their input goes out as before.

use std::time::{Duration, Instant};

use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::{ShellClient, ToplevelSurface, XdgToplevelSurfaceData};
use smithay::xwayland::{X11Surface, XWaylandClientData};

use ri3_tree::{ConId, WindowId};

use crate::focus::KeyboardFocusTarget;
use crate::state::Ri3;
use crate::windows::{Windows, root_surface};

/// Input events an app may have unconfirmed before the agent's next action waits: some 60 key presses. Well below what
/// fills a socket: each turn of ri3's event loop goes out on its own, which costs the socket ~1 KiB of its ~200, and
/// an action is at least one event. Half as many made a batch of 500 keys to a GTK entry three times slower (139 ms
/// instead of 46), twice as many gained a quarter.
pub const LIMIT: u32 = 128;
/// How long an app may take to confirm its input before the agent hears that it does not answer.
pub const PATIENCE: Duration = Duration::from_secs(10);
/// A new keymap (for characters the layout does not have) costs an app like this many events: it compiles it.
pub const KEYMAP: u32 = 8;
/// Input an app has not confirmed for so long does not hold up pictures and waits: the app hangs, and a picture shows
/// it as it is.
pub const RECENT: Duration = Duration::from_secs(2);

/// Who got input: what to ask, and where. A Wayland app is asked through one of its windows' `xdg_wm_base`.
#[derive(Clone)]
enum Peer {
    Wayland(ToplevelSurface),
    X11(Box<X11Surface>),
}

impl PartialEq for Peer {
    fn eq(&self, other: &Peer) -> bool {
        match (self, other) {
            (Peer::Wayland(a), Peer::Wayland(b)) => a.client() == b.client(),
            (Peer::X11(a), Peer::X11(b)) => a == b,
            _ => false,
        }
    }
}

impl Peer {
    fn alive(&self) -> bool {
        match self {
            Peer::Wayland(toplevel) => toplevel.client().alive(),
            Peer::X11(surface) => surface.alive() && surface.is_mapped(),
        }
    }

    fn is(&self, client: &ShellClient) -> bool {
        matches!(self, Peer::Wayland(toplevel) if toplevel.client() == *client)
    }

    /// How many answers in a row confirm what came before the first question.
    fn rounds(&self) -> u8 {
        match self {
            Peer::Wayland(_) => 1,
            Peer::X11(_) => 2,
        }
    }
}

struct Recipient {
    peer: Peer,
    /// The window it got input in last, and its name then as the tree has it (see [`Ri3::window_name`]): for messages.
    con: Option<ConId>,
    name: String,
    /// Events since the last question went out.
    fresh: u32,
    /// The question out: the events it asks about and the answers still to come for them.
    asked: Option<Asked>,
    /// Since when it owes an answer.
    owing_since: Option<Instant>,
    /// Answers in a row since it last got input (see [`Ri3::agent_probe`]).
    quiet_rounds: u8,
    /// The agent action it got input from last, and when.
    touched: u64,
    touched_at: Instant,
    /// When it closed a window of its own last.
    closed_at: Option<Instant>,
}

struct Asked {
    covers: u32,
    rounds_left: u8,
    /// Ours, or one somebody else asked (a toplevel drag) that we wait for before asking ourselves.
    ours: bool,
}

impl Recipient {
    fn new(peer: Peer, (con, name): (Option<ConId>, String)) -> Recipient {
        let touched_at = Instant::now();
        Recipient {
            peer,
            con,
            name,
            fresh: 0,
            asked: None,
            owing_since: None,
            quiet_rounds: 0,
            touched: 0,
            touched_at,
            closed_at: None,
        }
    }

    /// Whether it got input in the last [`RECENT`]: an app that has not answered for longer hangs, and is not waited for.
    fn recent(&self) -> bool {
        self.touched_at.elapsed() < RECENT
    }

    fn unconfirmed(&self) -> u32 {
        self.fresh + self.asked.as_ref().map_or(0, |a| a.covers)
    }
}

/// The apps that got agent input, and what became of it.
#[derive(Default)]
pub struct Acks {
    recipients: Vec<Recipient>,
    /// The note of a window that went away with input it never confirmed.
    gone: Option<String>,
    /// The note of one that went away right after it confirmed input: for what waits at the end of a batch only, as
    /// the app may have been ended from outside.
    crash: Option<String>,
    /// Timestamps of X11 pings: unique, never 0.
    stamp: u32,
    /// When all input was confirmed last.
    confirmed: Option<Instant>,
    /// Whether some was not, when that was looked at last.
    was_outstanding: bool,
    /// Counts the agent's input actions.
    action: u64,
}

impl Acks {
    /// Whether some app has input it has not confirmed.
    pub fn outstanding(&self) -> bool {
        self.recipients.iter().any(|r| r.unconfirmed() > 0)
    }

    /// Whether some app has input from the last [`RECENT`] it has not confirmed.
    pub fn pending(&self) -> bool {
        let cutoff = Instant::now().checked_sub(RECENT);
        self.owing(cutoff).is_some()
    }

    /// Since when the oldest unconfirmed input waits that came after `cutoff`.
    pub fn owing(&self, cutoff: Option<Instant>) -> Option<Instant> {
        let recent = |since: &Instant| cutoff.is_none_or(|cutoff| *since >= cutoff);
        self.recipients.iter().filter(|r| r.unconfirmed() > 0).filter_map(|r| r.owing_since).filter(recent).min()
    }

    /// An input action begins: its recipients are those whose pace it goes at.
    pub fn begin_action(&mut self) -> u64 {
        self.crash = None;
        self.action += 1;
        self.action
    }

    /// The last input action begun.
    pub fn current_action(&self) -> u64 {
        self.action
    }

    /// Whether an app that got input from `action` or later is too far behind for the agent to go on, and since when.
    pub fn behind(&self, action: u64) -> Option<Instant> {
        let behind = self.recipients.iter().filter(|r| r.touched >= action && r.unconfirmed() > LIMIT);
        behind.map(|r| r.owing_since.unwrap_or_else(Instant::now)).min()
    }

    /// Whether the app that got the last input action's input is too far behind.
    pub fn backlogged(&self) -> bool {
        self.behind(self.action).is_some()
    }

    /// When the last of the input was confirmed, if it all was.
    pub fn confirmed_at(&self) -> Option<Instant> {
        if self.outstanding() { None } else { self.confirmed }
    }

    /// The note of a window that went away with unconfirmed input, once.
    pub fn take_gone(&mut self) -> Option<String> {
        self.gone.take()
    }

    /// The same at the end of a batch, also of one that went away right after it took its input.
    pub fn take_gone_or_crash(&mut self) -> Option<String> {
        self.gone.take().or_else(|| self.crash.take())
    }

    /// Whether a client disconnected unexpectedly right after answering recent input.
    pub fn has_crash(&self) -> bool {
        self.crash.is_some()
    }

    /// The next time what is known here changes by time alone, without an answer: input stops counting as recent
    /// ([`RECENT`]), for [`Acks::pending`] and for the apps [`Ri3::agent_probe`] waits for. Answers come as events, which
    /// have the waits looked at again anyway.
    pub fn next_change(&self, now: Instant) -> Option<Instant> {
        let since = self.recipients.iter().flat_map(|r| [Some(r.touched_at), r.owing_since.filter(|_| r.unconfirmed() > 0)]);
        since.flatten().map(|at| at + RECENT).filter(|&at| at >= now).min()
    }

    /// Whether every app that got input lately was asked `rounds` times in a row without new input in between.
    fn quiet_for(&self, rounds: u8) -> bool {
        self.recipients.iter().filter(|r| r.recent()).all(|r| r.unconfirmed() == 0 && r.quiet_rounds >= rounds)
    }
}

/// Which way input went.
#[derive(Clone, Copy)]
pub enum Device {
    Keyboard,
    Pointer,
}

pub(super) fn describe(title: Option<&str>, app_id: Option<&str>) -> String {
    match (title.filter(|t| !t.is_empty()), app_id.filter(|a| !a.is_empty())) {
        (Some(title), Some(app_id)) => format!("{title:?} ({app_id})"),
        (Some(title), None) => format!("{title:?}"),
        (None, Some(app_id)) => format!("of {app_id}"),
        (None, None) => "without a title".into(),
    }
}

impl Ri3 {
    /// Notes `events` of agent input that went to whoever has the keyboard or the pointer now.
    pub(super) fn agent_input(&mut self, device: Device, events: u32) {
        let now = Instant::now();
        self.agent.burst.record_input(now);
        let Some((peer, window)) = self.input_peer(device) else { return };
        let acks = &mut self.agent.acks;
        let recipient = match acks.recipients.iter_mut().position(|r| r.peer == peer) {
            Some(i) => {
                let recipient = &mut acks.recipients[i];
                (recipient.con, recipient.name) = window;
                recipient
            }
            None => {
                acks.recipients.push(Recipient::new(peer, window));
                acks.recipients.last_mut().expect("just pushed")
            }
        };
        if recipient.unconfirmed() == 0 {
            recipient.owing_since = Some(now);
        }
        recipient.fresh += events;
        let backlogged = recipient.unconfirmed() > LIMIT;
        recipient.quiet_rounds = 0;
        recipient.touched = acks.action;
        recipient.touched_at = now;
        acks.was_outstanding = true;
        if backlogged {
            self.agent.burst.record_backlog();
        }
    }

    /// The app with the keyboard or the pointer, if it can be asked, and its window with its name.
    fn input_peer(&self, device: Device) -> Option<(Peer, (Option<ConId>, String))> {
        let surface = match device {
            Device::Keyboard => match self.seat.get_keyboard()?.current_focus()? {
                KeyboardFocusTarget::X11(surface) => return Some(self.x11_peer(&surface)),
                KeyboardFocusTarget::Surface(surface) => surface,
            },
            Device::Pointer => self.seat.get_pointer()?.current_focus()?.surface,
        };
        self.peer_of_surface(&surface)
    }

    fn peer_of_surface(&self, surface: &WlSurface) -> Option<(Peer, (Option<ConId>, String))> {
        let client = surface.client()?;
        if client.get_data::<XWaylandClientData>().is_some() {
            return self.windows.find_x11_by_surface(&root_surface(surface)).map(|x11| self.x11_peer(&x11));
        }
        let toplevels = self.xdg_shell_state.toplevel_surfaces();
        let mine = |t: &&ToplevelSurface| t.wl_surface().client().as_ref() == Some(&client);
        // The window the input is for, or else any window of the app (input to a popup).
        let root = root_surface(surface);
        let toplevel = toplevels.iter().find(|t| *t.wl_surface() == root).or_else(|| toplevels.iter().find(mine))?;
        let window = self.windows.find_by_surface(toplevel.wl_surface());
        let app_id = with_states(toplevel.wl_surface(), |states| {
            states.data_map.get::<XdgToplevelSurfaceData>()?.lock().ok()?.app_id.clone()
        });
        let name = self.window_name(window.as_ref().and_then(Windows::id_of), app_id.as_deref());
        Some((Peer::Wayland(toplevel.clone()), name))
    }

    fn x11_peer(&self, surface: &X11Surface) -> (Peer, (Option<ConId>, String)) {
        let id = self.windows.find_x11(surface).as_ref().and_then(Windows::id_of);
        (Peer::X11(Box::new(surface.clone())), self.window_name(id, Some(&surface.class())))
    }

    /// A window as the tree has it, a placeholder where its title is hidden after a secret: never what the app calls it
    /// meanwhile. Outside the tree only by its app.
    fn window_name(&self, id: Option<WindowId>, app_id: Option<&str>) -> (Option<ConId>, String) {
        let con = id.and_then(|id| self.tree.find_window(id));
        match con.and_then(|con| self.tree_name(con)) {
            Some(name) => (con, name),
            None => (con, describe(None, app_id)),
        }
    }

    /// The name of `con` as the tree has it now (see [`Ri3::window_name`]).
    fn tree_name(&self, con: ConId) -> Option<String> {
        let window = self.tree.try_get(con)?.window.as_ref()?;
        Some(describe(window.title.as_deref(), window.class.as_deref()))
    }

    /// Asks every app about the input it got since it was asked last. Runs at the end of every turn of the event loop,
    /// after the input went out, and when an answer comes.
    pub(super) fn agent_ask(&mut self) {
        self.agent_forget_gone();
        for i in 0..self.agent.acks.recipients.len() {
            let recipient = &self.agent.acks.recipients[i];
            if recipient.fresh == 0 || recipient.asked.is_some() {
                continue;
            }
            let peer = recipient.peer.clone();
            let asked = self.ask_peer(&peer);
            let recipient = &mut self.agent.acks.recipients[i];
            match asked {
                Ok(ours) => {
                    let covers = std::mem::take(&mut recipient.fresh);
                    let rounds_left = if ours { peer.rounds() } else { 1 };
                    // What somebody else asked covers nothing of ours: ask again after its answer.
                    recipient.asked = Some(if ours {
                        Asked { covers, rounds_left, ours }
                    } else {
                        recipient.fresh = covers;
                        Asked { covers: 0, rounds_left, ours }
                    });
                }
                // It cannot be asked: as before there were answers, its input counts as taken.
                Err(()) => {
                    recipient.fresh = 0;
                    recipient.quiet_rounds = u8::MAX;
                }
            }
        }
        self.agent.acks.recipients.retain(|r| r.unconfirmed() > 0 || r.asked.is_some() || r.quiet_rounds < u8::MAX);
        self.note_confirmed();
    }

    /// Sends a question. `Ok(false)`: one was out already, from somebody else.
    fn ask_peer(&mut self, peer: &Peer) -> Result<bool, ()> {
        match peer {
            Peer::Wayland(toplevel) => {
                use smithay::wayland::shell::PingError;
                match toplevel.client().send_ping(SERIAL_COUNTER.next_serial()) {
                    Ok(()) => Ok(true),
                    Err(PingError::PingAlreadyPending(_)) => Ok(false),
                    Err(PingError::DeadSurface) => Err(()),
                }
            }
            Peer::X11(surface) => {
                use smithay::xwayland::xwm::PingError;
                let acks = &mut self.agent.acks;
                acks.stamp = acks.stamp.wrapping_add(1).max(1);
                match surface.send_ping(acks.stamp) {
                    Ok(()) => Ok(true),
                    Err(PingError::PingAlreadyPending(_)) => Ok(false),
                    Err(_) => Err(()),
                }
            }
        }
    }

    /// An answer from a Wayland app.
    pub(super) fn agent_pong(&mut self, client: &ShellClient) {
        if let Some(peer) = self.agent.acks.recipients.iter().map(|r| &r.peer).find(|p| p.is(client)).cloned() {
            self.answered(&peer);
        }
    }

    /// An answer from an X11 window.
    pub fn agent_x11_pong(&mut self, surface: &X11Surface) {
        if self.agent_name.is_some() {
            self.answered(&Peer::X11(Box::new(surface.clone())));
            self.after_agent_answer();
        }
    }

    /// An X11 window was unmapped or destroyed: stop waiting on its `_NET_WM_PING`.
    pub fn agent_x11_closed(&mut self, surface: &X11Surface) {
        if self.agent_name.is_some() {
            self.peer_gone(&Peer::X11(Box::new(surface.clone())));
            self.after_agent_answer();
        }
    }

    /// Xwayland ended: drop every X11 window we were waiting on.
    pub fn agent_xwayland_gone(&mut self) {
        if self.agent_name.is_some() {
            self.agent_forget_gone();
            self.after_agent_answer();
        }
    }

    fn answered(&mut self, peer: &Peer) {
        let Some(recipient) = self.agent.acks.recipients.iter_mut().find(|r| r.peer == *peer) else { return };
        let Some(asked) = recipient.asked.as_mut() else { return };
        asked.rounds_left = asked.rounds_left.saturating_sub(1);
        if asked.rounds_left > 0 {
            // X11: ask once more about the same input.
            let (covers, peer) = (asked.covers, recipient.peer.clone());
            recipient.asked = None;
            match self.ask_peer(&peer) {
                Ok(true) => {
                    let recipient = self.agent.acks.recipients.iter_mut().find(|r| r.peer == peer).expect("found above");
                    recipient.asked = Some(Asked { covers, rounds_left: 1, ours: true });
                }
                Ok(false) => {
                    let recipient = self.agent.acks.recipients.iter_mut().find(|r| r.peer == peer).expect("found above");
                    recipient.fresh += covers;
                    recipient.asked = Some(Asked { covers: 0, rounds_left: 1, ours: false });
                }
                Err(()) => {
                    if let Some(recipient) = self.agent.acks.recipients.iter_mut().find(|r| r.peer == peer) {
                        recipient.fresh = 0;
                        recipient.quiet_rounds = u8::MAX;
                    }
                    self.agent_ask();
                }
            }
            return;
        }
        let ours = asked.ours;
        recipient.asked = None;
        if ours {
            // It answers: what came meanwhile is owed from now on.
            recipient.owing_since = (recipient.fresh > 0).then(Instant::now);
            if recipient.fresh == 0 {
                recipient.quiet_rounds = recipient.quiet_rounds.saturating_add(1);
            }
        }
        // Whatever came since is asked about at once.
        self.agent_ask();
    }

    /// A Wayland app's `xdg_wm_base` went away: it ended, or lost its connection. An app that quits closes its windows
    /// first; one that still has some crashed or lost its connection, and if that was right after the agent's input, the
    /// input may have been why.
    pub(super) fn agent_shell_gone(&mut self, client: &ShellClient) {
        if let Some(peer) = self.agent.acks.recipients.iter().map(|r| &r.peer).find(|p| p.is(client)).cloned() {
            self.peer_gone(&peer);
        }
    }

    /// A window went away. If its app is still there, it closed it itself, as apps that quit do before they go.
    pub fn agent_window_closed(&mut self, toplevel: &ToplevelSurface) {
        if self.agent_name.is_none() || toplevel.wl_surface().client().is_none() {
            return;
        }
        let client = toplevel.client();
        if let Some(recipient) = self.agent.acks.recipients.iter_mut().find(|r| r.peer.is(&client)) {
            recipient.closed_at = Some(Instant::now());
        }
    }

    fn peer_gone(&mut self, peer: &Peer) {
        let Some(i) = self.agent.acks.recipients.iter().position(|r| r.peer == *peer) else { return };
        let recipient = self.agent.acks.recipients.remove(i);
        // As the tree has the window now, or had it when it left; its title may have been hidden since the input.
        let closed = |con: ConId| self.agent.closed.iter().rev().find(|(c, _)| *c == con).map(|(_, name)| name.clone());
        let name = recipient.con.and_then(|con| self.tree_name(con).or_else(|| closed(con))).unwrap_or(recipient.name.clone());
        let acks = &mut self.agent.acks;
        // It closed a window of its own after its last input, while it was still there: it quit, as apps that quit
        // because of a key do, also where it never read the question about that key.
        let quit = recipient.closed_at.is_some_and(|closed| closed >= recipient.touched_at);
        // It ended right after input without closing a window since: it crashed (GTK may answer before it handles the
        // key it crashes on), or quit without closing its windows.
        let crashed = recipient.recent() && !quit;
        // X11 windows close without their app ending; only a Wayland app that ends is a loss.
        let note = || {
            format!(
                "the window {} went away with its app, before or right after it took your input: the app crashed or \
                 lost its connection (or quit without closing its windows). Take a screenshot to see what is there now",
                name
            )
        };
        if matches!(peer, Peer::Wayland(_)) && recipient.unconfirmed() > 0 && !quit {
            acks.gone = Some(note());
        } else if matches!(peer, Peer::Wayland(_)) && crashed {
            acks.crash = Some(note());
        }
        self.note_confirmed();
    }

    /// Forgets recipients that are no more (X11 windows that closed, apps that ended without ri3 hearing of it).
    fn agent_forget_gone(&mut self) {
        let dead: Vec<Peer> =
            self.agent.acks.recipients.iter().filter(|r| !r.peer.alive()).map(|r| r.peer.clone()).collect();
        for peer in dead {
            self.peer_gone(&peer);
        }
    }

    fn note_confirmed(&mut self) {
        let acks = &mut self.agent.acks;
        let outstanding = acks.outstanding();
        if std::mem::replace(&mut acks.was_outstanding, outstanding) && !outstanding {
            acks.confirmed = Some(Instant::now());
        }
    }

    /// Asks every app that got input, and the one with the keyboard, once more, without new input: an answer to that
    /// means the app also went through what it queued for itself while it read the input (GTK handles what it read
    /// before it reads again). Returns whether all of them answered `rounds` times in a row since their last input.
    pub(super) fn agent_probe(&mut self, rounds: u8) -> bool {
        self.agent_forget_gone();
        if let Some((peer, window)) = self.input_peer(Device::Keyboard)
            && !self.agent.acks.recipients.iter().any(|r| r.peer == peer)
        {
            self.agent.acks.recipients.push(Recipient::new(peer, window));
        }
        if self.agent.acks.quiet_for(rounds) {
            return true;
        }
        for i in 0..self.agent.acks.recipients.len() {
            let recipient = &self.agent.acks.recipients[i];
            if recipient.asked.is_some() || recipient.unconfirmed() > 0 || recipient.quiet_rounds >= rounds || !recipient.recent() {
                continue;
            }
            let peer = recipient.peer.clone();
            let asked = self.ask_peer(&peer);
            let recipient = &mut self.agent.acks.recipients[i];
            match asked {
                Ok(ours) => recipient.asked = Some(Asked { covers: 0, rounds_left: if ours { peer.rounds() } else { 1 }, ours }),
                Err(()) => recipient.quiet_rounds = u8::MAX,
            }
        }
        self.agent.acks.quiet_for(rounds)
    }

    /// Whoever waits for answers goes on.
    pub(super) fn after_agent_answer(&mut self) {
        self.type_queued(false);
        self.poll_agent_waits();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_are_named_as_the_agent_sees_them() {
        assert_eq!(describe(Some("Untitled"), Some("org.xfce.mousepad")), "\"Untitled\" (org.xfce.mousepad)");
        assert_eq!(describe(Some(""), Some("foot")), "of foot");
        assert_eq!(describe(None, None), "without a title");
    }
}
