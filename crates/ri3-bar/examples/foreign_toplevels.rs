//! A taskbar stand-in for testing the compositor's window list (`wlr-foreign-toplevel-management` and
//! `ext-foreign-toplevel-list`), used by `tests/e2e/window-list.sh`.
//!
//!     foreign_toplevels list             the windows as both protocols show them, then exit
//!     foreign_toplevels watch            a line for everything that changes after the windows were listed, until killed
//!     foreign_toplevels ACTION TITLE     activate, close, fullscreen, unfullscreen or minimize a window
//!     foreign_toplevels fullscreen TITLE OUTPUT
//!     foreign_toplevels identifier TITLE   the window's identifier in the ext list (`grim -T` takes it)

use std::collections::HashMap;

use wayland_client::protocol::{wl_output, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

#[derive(Default, Clone)]
struct Window {
    title: String,
    app_id: String,
    identifier: String,
    states: Vec<&'static str>,
    outputs: Vec<String>,
    parent: Option<String>,
}

#[derive(Default)]
struct App {
    manager: Option<ZwlrForeignToplevelManagerV1>,
    list: Option<ExtForeignToplevelListV1>,
    seat: Option<wl_seat::WlSeat>,
    outputs: Vec<wl_output::WlOutput>,
    output_names: HashMap<u32, String>,
    /// In the order they were announced.
    windows: Vec<(ZwlrForeignToplevelHandleV1, Window)>,
    listed: Vec<(ExtForeignToplevelHandleV1, Window)>,
    watching: bool,
}

fn say(line: String) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn describe(w: &Window) -> String {
    let mut line = format!("{} ({})", w.title, w.app_id);
    for word in w.states.iter().map(|s| s.to_string()).chain(w.outputs.iter().map(|o| format!("on {o}"))) {
        line += &format!(", {word}");
    }
    if let Some(parent) = &w.parent {
        line += &format!(", child of {parent}");
    }
    line
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let conn = Connection::connect_to_env().expect("Wayland");
    let mut queue = conn.new_event_queue::<App>();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut app = App::default();
    for _ in 0..3 {
        queue.roundtrip(&mut app).expect("roundtrip");
    }
    assert!(app.manager.is_some() && app.list.is_some(), "the compositor lacks a window list protocol");
    match (args.first().map(String::as_str), args.get(1)) {
        (Some("list"), None) => {
            app.windows.iter().for_each(|(_, w)| say(describe(w)));
            let titles: Vec<&str> = app.listed.iter().map(|(_, w)| w.title.as_str()).collect();
            say(format!("ext list: {}", titles.join(", ")));
        }
        (Some("watch"), None) => {
            app.watching = true;
            while queue.blocking_dispatch(&mut app).is_ok() {}
        }
        (Some("identifier"), Some(title)) => {
            let listed = app.listed.iter().find(|(_, w)| w.title == *title);
            say(listed.map(|(_, w)| w.identifier.clone()).unwrap_or_else(|| "none".into()));
        }
        (Some(action), Some(title)) => {
            let Some((handle, _)) = app.windows.iter().find(|(_, w)| w.title == *title) else {
                eprintln!("no window {title}");
                std::process::exit(1);
            };
            match action {
                "activate" => handle.activate(app.seat.as_ref().expect("a seat")),
                "close" => handle.close(),
                "fullscreen" => {
                    let wanted = args.get(2);
                    let output = app.outputs.iter().find(|o| app.output_names.get(&o.id().protocol_id()) == wanted);
                    assert!(wanted.is_none() || output.is_some(), "no output {wanted:?}");
                    handle.set_fullscreen(output.filter(|_| wanted.is_some()));
                }
                "unfullscreen" => handle.unset_fullscreen(),
                "minimize" => handle.set_minimized(),
                _ => panic!("unknown action {action}"),
            }
            queue.roundtrip(&mut app).expect("roundtrip");
        }
        _ => {
            eprintln!("usage: foreign_toplevels list | watch | activate|close|fullscreen|unfullscreen|minimize TITLE [OUTPUT]");
            std::process::exit(2);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(app: &mut App, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<App>) {
        let wl_registry::Event::Global { name, interface, version } = event else { return };
        match interface.as_str() {
            "zwlr_foreign_toplevel_manager_v1" => app.manager = Some(registry.bind(name, version.min(3), qh, ())),
            "ext_foreign_toplevel_list_v1" => app.list = Some(registry.bind(name, 1, qh, ())),
            "wl_seat" => app.seat = Some(registry.bind(name, 1, qh, ())),
            "wl_output" => app.outputs.push(registry.bind(name, version.min(4), qh, ())),
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for App {
    fn event(app: &mut App, output: &wl_output::WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {
        if let wl_output::Event::Name { name } = event {
            app.output_names.insert(output.id().protocol_id(), name);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for App {
    fn event(_: &mut App, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for App {
    fn event(
        app: &mut App,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            app.windows.push((toplevel, Window::default()));
        }
    }

    event_created_child!(App, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for App {
    fn event(
        app: &mut App,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Event;
        let name_of = |output: &wl_output::WlOutput| app.output_names.get(&output.id().protocol_id()).cloned().unwrap_or_default();
        let parent_title = |parent: &ZwlrForeignToplevelHandleV1| app.windows.iter().find(|(h, _)| h == parent).map(|(_, w)| w.title.clone());
        let Some(i) = app.windows.iter().position(|(h, _)| h == handle) else { return };
        match event {
            Event::Title { title } => app.windows[i].1.title = title,
            Event::AppId { app_id } => app.windows[i].1.app_id = app_id,
            Event::OutputEnter { output } => {
                let name = name_of(&output);
                app.windows[i].1.outputs.push(name);
            }
            Event::OutputLeave { output } => {
                let name = name_of(&output);
                app.windows[i].1.outputs.retain(|o| *o != name);
            }
            Event::State { state } => {
                let names = ["maximized", "minimized", "activated", "fullscreen"];
                let numbers = state.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c));
                app.windows[i].1.states = numbers.map(|n| names[n as usize]).collect();
            }
            Event::Parent { parent } => {
                let title = parent.as_ref().and_then(parent_title);
                app.windows[i].1.parent = title;
            }
            Event::Done if app.watching => say(describe(&app.windows[i].1)),
            Event::Closed => {
                let (handle, window) = app.windows.remove(i);
                handle.destroy();
                if app.watching {
                    say(format!("{} closed", window.title));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for App {
    fn event(
        app: &mut App,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            app.listed.push((toplevel, Window::default()));
        }
    }

    event_created_child!(App, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for App {
    fn event(
        app: &mut App,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        use ext_foreign_toplevel_handle_v1::Event;
        match event {
            Event::Title { title } => {
                if let Some((_, w)) = app.listed.iter_mut().find(|(h, _)| h == handle) {
                    w.title = title;
                }
            }
            Event::Identifier { identifier } => {
                if let Some((_, w)) = app.listed.iter_mut().find(|(h, _)| h == handle) {
                    w.identifier = identifier;
                }
            }
            Event::Closed => app.listed.retain(|(h, _)| h != handle),
            _ => {}
        }
    }
}
