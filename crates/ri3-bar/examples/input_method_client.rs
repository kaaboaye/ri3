//! A small input method (`input-method-v2`), for the end-to-end tests and as an example for tools that insert text.
//!
//!     input_method_client type TEXT   inserts TEXT into the focused text field like a dictation tool would and exits;
//!                                     `no text field` (status 1) if the focused app has none, `unavailable`
//!                                     (status 2) if there is another input method. Such a tool then types through
//!                                     `zwp_virtual_keyboard_v1` instead.
//!     input_method_client serve       stays and does what it reads, one command per line:
//!         commit TEXT, preedit TEXT   into the focused text field
//!         delete BEFORE AFTER         bytes around its cursor
//!         popup WIDTH HEIGHT RRGGBB   shows a popup (`popup` alone takes it away)
//!         grab, release               takes the keyboard: x becomes 漢, other keys are passed on
//!     input_method_client keys CODE…  no input method, but a keyboard like the user's: presses and releases keys by
//!                                     their evdev codes in the seat's layout; `+CODE` and `-CODE` do one of the two
//!
//! `serve` prints what it hears, one line per event.

use std::io::{BufRead, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::time::Duration;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{EventLoop, channel};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_keyboard::KeyState;
use wayland_client::protocol::{wl_output, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle, WEnum};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

/// How long an app may take to say that it has a text field, once it hears of an input method.
const PATIENCE: Duration = Duration::from_millis(500);
/// A request has to fit into 4096 bytes.
const MAX_BYTES: usize = 4000;
const KEY_X: u32 = 45;

fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

struct App {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    input_method: ZwpInputMethodV2,
    virtual_keyboard: ZwpVirtualKeyboardV1,
    /// The `done` events so far: what `commit` has to name.
    serial: u32,
    popup: Option<(ZwpInputPopupSurfaceV2, wl_surface::WlSurface)>,
    grab: Option<ZwpInputMethodKeyboardGrabV2>,
    /// The text to insert and leave, with `type`.
    once: Option<String>,
    exit: Option<i32>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "keys") {
        return keys::press(&args[1..]);
    }
    let once = match (args.first().map(String::as_str), args.get(1)) {
        (Some("type"), Some(text)) => Some(text.clone()),
        (Some("serve"), None) => None,
        _ => {
            eprintln!("usage: input_method_client type TEXT | serve | keys CODE…");
            std::process::exit(2);
        }
    };
    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, queue) = registry_queue_init(&conn).expect("registry");
    let qh: QueueHandle<App> = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new().expect("event loop");
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle()).expect("wayland source");

    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, Noop).expect("wl_seat");
    let manager: ZwpInputMethodManagerV2 = globals.bind(&qh, 1..=1, Noop).expect("input-method-v2");
    let keyboards: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("virtual-keyboard-v1");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).expect("wl_compositor"),
        pool: SlotPool::new(4096, &shm).expect("pool"),
        shm,
        input_method: manager.get_input_method(&seat, &qh, Events),
        virtual_keyboard: keyboards.create_virtual_keyboard(&seat, &qh, Noop),
        serial: 0,
        popup: None,
        grab: None,
        once,
        exit: None,
    };
    if app.once.is_some() {
        let give_up = |_, _: &mut _, app: &mut App| {
            say("no text field");
            app.exit = Some(1);
            TimeoutAction::Drop
        };
        event_loop.handle().insert_source(Timer::from_duration(PATIENCE), give_up).expect("timer");
    } else {
        let (sender, commands) = channel::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        let handle = move |event: channel::Event<String>, _: &mut _, app: &mut App| match event {
            channel::Event::Msg(line) => app.run(&qh, &line),
            channel::Event::Closed => app.exit = Some(0),
        };
        event_loop.handle().insert_source(commands, handle).expect("channel");
    }
    while app.exit.is_none() {
        if event_loop.dispatch(None, &mut app).is_err() {
            break;
        }
    }
    let _ = conn.roundtrip();
    std::process::exit(app.exit.unwrap_or(0));
}

impl App {
    fn run(&mut self, qh: &QueueHandle<App>, line: &str) {
        let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
        let words: Vec<&str> = rest.split(' ').collect();
        let number = |i: usize| words.get(i).and_then(|w| w.parse::<u32>().ok()).unwrap_or(0);
        match command {
            "commit" => self.input_method.commit_string(rest.into()),
            "preedit" => {
                let end = rest.len() as i32;
                self.input_method.set_preedit_string(rest.into(), end, end);
            }
            "delete" => self.input_method.delete_surrounding_text(number(0), number(1)),
            "popup" => return self.show_popup(qh, (number(0), number(1)), words.get(2).and_then(|c| u32::from_str_radix(c, 16).ok())),
            "grab" => return self.grab = Some(self.input_method.grab_keyboard(qh, Keys)),
            "release" => {
                if let Some(grab) = self.grab.take() {
                    grab.release();
                }
                return;
            }
            _ => return say(&format!("what is '{line}'?")),
        }
        self.input_method.commit(self.serial);
    }

    fn insert(&mut self, text: &str) {
        let mut rest = text;
        while !rest.is_empty() {
            let end = rest.floor_char_boundary(MAX_BYTES);
            self.input_method.commit_string(rest[..end].into());
            self.input_method.commit(self.serial);
            rest = &rest[end..];
        }
    }

    fn show_popup(&mut self, qh: &QueueHandle<App>, (w, h): (u32, u32), color: Option<u32>) {
        let Some(color) = color else {
            if let Some((popup, surface)) = self.popup.take() {
                popup.destroy();
                surface.destroy();
            }
            return;
        };
        let (_, surface) = self.popup.get_or_insert_with(|| {
            let surface = self.compositor.create_surface(qh);
            (self.input_method.get_input_popup_surface(&surface, qh, Popup), surface)
        });
        let (w, h) = (w as i32, h as i32);
        let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888).expect("buffer");
        for pixel in canvas.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&color.to_le_bytes());
        }
        buffer.attach_to(surface).expect("attach");
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
    }
}

struct Events;

impl Dispatch2<ZwpInputMethodV2, App> for Events {
    fn event(&self, app: &mut App, _: &ZwpInputMethodV2, event: zwp_input_method_v2::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_input_method_v2::Event;
        let quiet = app.once.is_some();
        let tell = |line: String| if !quiet { say(&line) };
        match event {
            Event::Activate => tell("activate".into()),
            Event::Deactivate => tell("deactivate".into()),
            Event::SurroundingText { text, cursor, anchor } => tell(format!("surrounding '{text}' {cursor} {anchor}")),
            Event::ContentType { hint, purpose } => tell(format!("content {:?} {:?}", u32::from(hint), u32::from(purpose))),
            Event::Done => {
                app.serial += 1;
                if let Some(text) = app.once.take() {
                    app.insert(&text);
                    say("typed");
                    app.exit = Some(0);
                }
            }
            Event::Unavailable => {
                say("unavailable");
                app.exit = Some(2);
            }
            _ => {}
        }
    }
}

struct Keys;

impl Dispatch2<ZwpInputMethodKeyboardGrabV2, App> for Keys {
    fn event(
        &self,
        app: &mut App,
        _: &ZwpInputMethodKeyboardGrabV2,
        event: zwp_input_method_keyboard_grab_v2::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        use zwp_input_method_keyboard_grab_v2::Event;
        match event {
            Event::Keymap { format, fd, size } => {
                let fd: OwnedFd = fd;
                app.virtual_keyboard.keymap(format.into(), fd.as_fd(), size);
            }
            Event::Key { time, key, state, .. } => {
                let pressed = state == WEnum::Value(KeyState::Pressed);
                say(&format!("key {key} {}", if pressed { "down" } else { "up" }));
                if key != KEY_X {
                    app.virtual_keyboard.key(time, key, state.into());
                } else if pressed {
                    app.insert("漢");
                }
            }
            Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                app.virtual_keyboard.modifiers(mods_depressed, mods_latched, mods_locked, group);
            }
            _ => {}
        }
    }
}

struct Popup;

impl Dispatch2<ZwpInputPopupSurfaceV2, App> for Popup {
    fn event(&self, _: &mut App, _: &ZwpInputPopupSurfaceV2, event: zwp_input_popup_surface_v2::Event, _: &Connection, _: &QueueHandle<App>) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle { x, y, width, height } = event {
            say(&format!("cursor {x},{y} {width}x{height}"));
        }
    }
}

struct Noop;

impl<I: Proxy> Dispatch2<I, App> for Noop {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);

/// A keyboard like the user's.
mod keys {
    use std::os::fd::AsFd;

    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_registry, wl_seat::WlSeat};
    use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
    use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    };

    struct Keys;

    delegate_noop!(Keys: ignore WlSeat);
    delegate_noop!(Keys: ZwpVirtualKeyboardManagerV1);
    delegate_noop!(Keys: ZwpVirtualKeyboardV1);

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Keys {
        fn event(
            _: &mut Keys,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Keys>,
        ) {
        }
    }

    pub fn press(codes: &[String]) {
        let conn = Connection::connect_to_env().expect("Wayland");
        let (globals, mut queue) = registry_queue_init::<Keys>(&conn).expect("registry");
        let qh = queue.handle();
        let seat: WlSeat = globals.bind(&qh, 1..=1, ()).expect("wl_seat");
        let manager: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).expect("virtual-keyboard-v1");
        let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
        // Without a keymap of its own (format 0) its keys are the seat's.
        keyboard.keymap(0, std::fs::File::open("/dev/null").expect("/dev/null").as_fd(), 0);
        for code in codes {
            let key = code.trim_start_matches(['+', '-']).parse().expect("CODE");
            if !code.starts_with('-') {
                keyboard.key(0, key, 1);
            }
            if !code.starts_with('+') {
                keyboard.key(0, key, 0);
            }
            queue.roundtrip(&mut Keys).expect("roundtrip");
        }
    }
}
