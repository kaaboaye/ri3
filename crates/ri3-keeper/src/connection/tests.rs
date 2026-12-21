//! A client and a compositor played by hand. Messages show up as text, like with `WAYLAND_DEBUG`, with the ids
//! the receiving side sees.

use std::collections::HashMap;

use super::*;

const COMPOSITOR: u32 = 1;
const SHM: u32 = 2;
const SHELL: u32 = 3;
const SEAT: u32 = 4;
const DATA: u32 = 5;
const CONTROL: u32 = 6;

/// The globals in the order the compositor announces them.
const GLOBALS: [(u32, &str, u32); 6] = [
    (COMPOSITOR, "wl_compositor", 5),
    (SHM, "wl_shm", 1),
    (SHELL, "xdg_wm_base", 5),
    (SEAT, "wl_seat", 7),
    (DATA, "wl_data_device_manager", 3),
    (CONTROL, "ext_data_control_manager_v1", 1),
];

struct World {
    connection: Connection,
    /// Globals beyond [`GLOBALS`], which a new compositor has too.
    more: Vec<(u32, &'static str, u32)>,
    /// What lives at which id on the compositor.
    objects: HashMap<u32, &'static Interface>,
}

fn n(n: u32) -> Arg {
    Arg::Number(n)
}
fn o(id: u32) -> Arg {
    Arg::Object(id)
}
fn new(id: u32) -> Arg {
    Arg::NewId(id)
}
fn s(text: &str) -> Arg {
    Arg::Str(Some(text.as_bytes().to_vec()))
}
fn fd() -> Arg {
    Arg::Fd(Rc::new(std::fs::File::open("/dev/null").unwrap().into()))
}

fn at(id: u32) -> String {
    if id >= SERVER_IDS { format!("@s{}", id - SERVER_IDS) } else { format!("@{id}") }
}

fn show(args: &[Arg]) -> String {
    let show = |arg: &Arg| match arg {
        Arg::Number(n) => (*n as i32).to_string(),
        Arg::Str(text) => format!("{:?}", text.as_ref().map(|t| String::from_utf8_lossy(t)).unwrap_or_default()),
        Arg::Object(id) => at(*id),
        Arg::NewId(id) => format!("new {}", at(*id)),
        Arg::Array(_) => "array".into(),
        Arg::Fd(_) => "fd".into(),
    };
    args.iter().map(show).collect::<Vec<_>>().join(", ")
}

impl World {
    /// A client with a registry at id 2 that bound the globals at ids 3 to 8.
    fn new() -> World {
        let mut world =
            World { connection: Connection::new(), more: Vec::new(), objects: HashMap::from([(1, WlDisplay::interface())]) };
        world.request(1, "get_registry", &[new(2)]);
        world.server();
        world.announce(&GLOBALS);
        for (i, (name, interface, version)) in GLOBALS.into_iter().enumerate() {
            world.request(2, "bind", &[n(name), s(interface), n(version), new(3 + i as u32)]);
        }
        world.server();
        world.client();
        world
    }

    fn announce(&mut self, globals: &[(u32, &str, u32)]) {
        let registry = *self.objects.iter().find(|(_, i)| i.name == "wl_registry").unwrap().0;
        for (name, interface, version) in globals {
            self.event(registry, "global", &[n(*name), s(interface), n(*version)]);
        }
    }

    /// The client binds one more global as `id`.
    fn bind(&mut self, id: u32, interface: &'static str) {
        let name = 20 + id;
        self.more.push((name, interface, 1));
        self.announce(&[(name, interface, 1)]);
        self.request(2, "bind", &[n(name), s(interface), n(1), new(id)]);
        self.server();
        self.client();
    }

    /// The client says something.
    fn request(&mut self, id: u32, name: &str, args: &[Arg]) {
        let interface = self.connection.client.get(id).unwrap_or_else(|| panic!("the client has no @{id}")).interface;
        let opcode = interface.requests.iter().position(|r| r.name == name).expect(name) as u16;
        let (header, body, mut fds) = message(id, opcode, args);
        self.connection.request(header, &body, &mut fds).unwrap();
    }

    /// The compositor says something.
    fn event(&mut self, id: u32, name: &str, args: &[Arg]) {
        let interface = self.objects[&id];
        let opcode = interface.events.iter().position(|e| e.name == name).expect(name) as u16;
        for (arg, child) in args.iter().zip(std::iter::repeat(interface.events[opcode as usize].child_interface)) {
            if let (Arg::NewId(id), Some(child)) = (arg, child) {
                self.objects.insert(*id, child);
            }
        }
        if let ("delete_id", [Arg::Number(id)]) = (name, args) {
            self.objects.remove(id);
        }
        let (header, body, mut fds) = message(id, opcode, args);
        self.connection.server_event(header, &body, &mut fds).unwrap();
    }

    /// The id on the compositor of what the client knows as `id`. They differ after a restart.
    fn on_server(&self, id: u32) -> u32 {
        self.connection.client.get(id).unwrap().server_id.get()
    }

    /// The compositor answers with the size of the window made by [`World::window`].
    fn configure(&mut self, serial: u32) {
        self.event(self.on_server(11), "configure", &[n(640), n(480), Arg::Array(vec![])]);
        self.event(self.on_server(10), "configure", &[n(serial)]);
    }

    /// What the compositor received, as text. It confirms destroyed objects like libwayland.
    fn server(&mut self) -> Vec<String> {
        let mut seen = Vec::new();
        let mut ended = Vec::new();
        let outbox = std::mem::take(&mut self.connection.to_server);
        read(&outbox, |id, opcode, body, fds| {
            let interface = *self.objects.get(&id).unwrap_or_else(|| panic!("the compositor has no @{id}: {seen:?}"));
            let desc = &interface.requests[opcode as usize];
            let args = wire::parse(desc, body, fds).unwrap();
            for arg in &args {
                if let Arg::NewId(id) = arg {
                    let child = desc.child_interface.or_else(|| global(args[1].string().unwrap()));
                    assert!(self.objects.insert(*id, child.unwrap()).is_none(), "@{id} is taken: {seen:?}");
                }
            }
            seen.push(format!("{}{}.{}({})", interface.name, at(id), desc.name, show(&args)));
            if desc.is_destructor {
                self.objects.remove(&id);
                ended.push(id);
            }
        });
        for id in ended {
            self.event(1, "delete_id", &[n(id)]);
        }
        seen
    }

    /// What the client received, as text, without confirmations of ids.
    fn client(&mut self) -> Vec<String> {
        let mut seen = Vec::new();
        let outbox = std::mem::take(&mut self.connection.to_client);
        let connection = &self.connection;
        read(&outbox, |id, opcode, body, fds| {
            let Some(object) = connection.client.get(id) else {
                return seen.push(format!("event {opcode} for the former @{id}"));
            };
            let desc = &object.interface.events[opcode as usize];
            let args = wire::parse(desc, body, fds).unwrap();
            if desc.name != "delete_id" {
                seen.push(format!("{}{}.{}({})", object.interface.name, at(id), desc.name, show(&args)));
            }
        });
        seen
    }

    /// A new compositor, which answers until the client's objects exist again. Returns everything it was asked
    /// for after the globals.
    fn restart(&mut self) -> Vec<String> {
        self.objects = HashMap::from([(1, WlDisplay::interface())]);
        self.connection.restart();
        assert_eq!(self.server(), ["wl_display@1.get_registry(new @2)", "wl_display@1.sync(new @3)"]);
        // It numbers its globals differently.
        let globals: Vec<_> = GLOBALS.iter().chain(&self.more).map(|(name, interface, version)| (name + 100, *interface, *version)).collect();
        self.announce(&globals);
        self.synchronized(3);
        self.server()
    }

    fn synchronized(&mut self, callback: u32) {
        self.event(callback, "done", &[n(0)]);
        self.event(1, "delete_id", &[n(callback)]);
    }

    fn id_of(&self, interface: &str) -> u32 {
        *self.objects.iter().find(|(_, i)| i.name == interface).unwrap_or_else(|| panic!("no {interface}")).0
    }

    /// Another window: surface `id`, xdg_surface `id + 1`, toplevel `id + 2`, with a first size and a buffer (`id + 3`)
    /// from `pool`.
    fn window_at(&mut self, id: u32, pool: u32) {
        self.request(3, "create_surface", &[new(id)]);
        self.request(5, "get_xdg_surface", &[new(id + 1), o(id)]);
        self.request(id + 1, "get_toplevel", &[new(id + 2)]);
        self.request(id, "commit", &[]);
        self.server();
        self.event(id + 1, "configure", &[n(7)]);
        self.request(id + 1, "ack_configure", &[n(7)]);
        self.request(pool, "create_buffer", &[new(id + 3), n(0), n(5), n(5), n(20), n(0)]);
        self.request(id, "attach", &[o(id + 3), n(0), n(0)]);
        self.request(id, "commit", &[]);
        self.server();
        self.client();
    }

    /// A window: surface 10, xdg_surface 11, toplevel 12, with a first size and a buffer (14, from pool 13).
    fn window(&mut self) {
        self.request(3, "create_surface", &[new(9)]);
        self.request(5, "get_xdg_surface", &[new(10), o(9)]);
        self.request(10, "get_toplevel", &[new(11)]);
        self.request(11, "set_title", &[s("one")]);
        self.request(11, "set_title", &[s("two")]);
        self.request(9, "commit", &[]);
        self.server();
        self.event(11, "configure", &[n(640), n(480), Arg::Array(vec![])]);
        self.event(10, "configure", &[n(7)]);
        self.request(10, "ack_configure", &[n(7)]);
        self.request(4, "create_pool", &[new(12), fd(), n(100)]);
        self.request(12, "create_buffer", &[new(13), n(0), n(5), n(5), n(20), n(0)]);
        self.request(9, "attach", &[o(13), n(0), n(0)]);
        self.request(9, "damage", &[n(0), n(0), n(5), n(5)]);
        self.request(9, "commit", &[]);
        self.server();
        self.client();
    }
}

fn message(id: u32, opcode: u16, args: &[Arg]) -> (Header, Vec<u8>, VecDeque<OwnedFd>) {
    let (mut bytes, mut fds) = (Vec::new(), VecDeque::new());
    wire::write(id, opcode, args, &mut bytes, &mut fds);
    let header = wire::header(&bytes).unwrap().unwrap();
    (header, bytes[wire::HEADER..].to_vec(), fds.iter().map(|fd| fd.try_clone().unwrap()).collect())
}

fn read(outbox: &Outbox, mut each: impl FnMut(u32, u16, &[u8], &mut VecDeque<OwnedFd>)) {
    let mut fds = outbox.fds.iter().map(|fd| fd.try_clone().unwrap()).collect();
    let mut bytes = &outbox.bytes[..];
    while let Some(header) = wire::header(bytes).unwrap() {
        each(header.object, header.opcode, &bytes[wire::HEADER..header.size], &mut fds);
        bytes = &bytes[header.size..];
    }
    assert!(bytes.is_empty() && fds.is_empty());
}

#[test]
fn messages_pass_unchanged() {
    let mut w = World::new();
    w.request(3, "create_surface", &[new(9)]);
    w.request(9, "set_buffer_scale", &[n(2)]);
    assert_eq!(w.server(), ["wl_compositor@3.create_surface(new @9)", "wl_surface@9.set_buffer_scale(2)"]);
    w.request(7, "get_data_device", &[new(10), o(6)]);
    w.server();
    w.event(10, "data_offer", &[new(SERVER_IDS)]);
    w.event(SERVER_IDS, "offer", &[s("text/plain")]);
    assert_eq!(w.client(), ["wl_data_device@10.data_offer(new @s0)", "wl_data_offer@s0.offer(\"text/plain\")"]);
}

#[test]
fn a_window_comes_back_with_its_contents() {
    let mut w = World::new();
    w.window();
    let asked = w.restart();
    // The compositor's ids are one ahead: the keeper used one to wait for the globals.
    assert_eq!(
        asked[6..],
        [
            "wl_compositor@4.create_surface(new @10)",
            "xdg_wm_base@6.get_xdg_surface(new @11, @10)",
            "xdg_surface@11.get_toplevel(new @12)",
            "xdg_toplevel@12.set_title(\"two\")",
            "wl_shm@5.create_pool(new @13, fd, 100)",
            "wl_shm_pool@13.create_buffer(new @14, 0, 5, 5, 20, 0)",
            "wl_surface@10.commit()",
        ]
    );
    assert_eq!(w.client(), [""; 0], "the client hears nothing yet");
    w.configure(1);
    assert_eq!(
        w.server(),
        [
            "xdg_surface@11.ack_configure(1)",
            "wl_surface@10.attach(@14, 0, 0)",
            "wl_surface@10.damage_buffer(0, 0, 2147483647, 2147483647)",
            "wl_surface@10.commit()",
        ]
    );
    assert!(w.connection.is_live());
    assert_eq!(w.client(), ["xdg_toplevel@11.configure(640, 480, array)", "xdg_surface@10.configure(1)"]);
    // The client acknowledges the size too; the compositor heard that already.
    w.request(10, "ack_configure", &[n(1)]);
    w.request(9, "commit", &[]);
    assert_eq!(w.server(), ["wl_surface@10.commit()"]);
}

#[test]
fn an_answer_to_the_old_compositor_is_dropped() {
    let mut w = World::new();
    w.window();
    w.event(10, "configure", &[n(8)]);
    w.restart();
    w.configure(1);
    w.server();
    w.request(10, "ack_configure", &[n(8)]);
    assert_eq!(w.server(), [""; 0]);
    w.configure(2);
    w.request(10, "ack_configure", &[n(2)]);
    assert_eq!(w.server(), ["xdg_surface@11.ack_configure(2)"]);
}

#[test]
fn sizes_the_keeper_answered_are_not_answered_again() {
    // Seen with Chromium: one window got a second size before the other one got its first. The keeper answered the
    // second one, so the compositor forgot the first, and the client's own answer to that ended the client.
    let mut w = World::new();
    w.window();
    w.window_at(14, 12);
    w.restart();
    w.client();
    let (one, two) = (w.on_server(10), w.on_server(15));
    w.event(one, "configure", &[n(1)]);
    w.event(one, "configure", &[n(2)]);
    assert_eq!(w.server(), [""; 0], "the other window has no size yet");
    w.event(two, "configure", &[n(3)]);
    let shown = w.server();
    assert!(shown.contains(&format!("xdg_surface@{one}.ack_configure(2)")), "{shown:#?}");
    assert!(shown.contains(&format!("xdg_surface@{two}.ack_configure(3)")), "{shown:#?}");
    assert!(w.connection.is_live());
    assert_eq!(w.client(), ["xdg_surface@10.configure(1)", "xdg_surface@10.configure(2)", "xdg_surface@15.configure(3)"]);
    // The client answers every size, like Chromium.
    w.request(10, "ack_configure", &[n(1)]);
    w.request(10, "ack_configure", &[n(2)]);
    w.request(15, "ack_configure", &[n(3)]);
    assert_eq!(w.server(), [""; 0]);
    w.event(one, "configure", &[n(4)]);
    w.request(10, "ack_configure", &[n(4)]);
    assert_eq!(w.server(), [format!("xdg_surface@{one}.ack_configure(4)")]);
}

#[test]
fn windows_are_made_again_in_their_order_each_with_its_icon() {
    let mut w = World::new();
    // Like Chromium: the icon manager is bound at the start, the windows come later.
    w.bind(9, "xdg_toplevel_icon_manager_v1");
    w.request(4, "create_pool", &[new(10), fd(), n(100)]);
    w.window_at(11, 10);
    w.window_at(15, 10);
    for (toplevel, icon, name) in [(13, 19, "one"), (17, 20, "two")] {
        w.request(9, "create_icon", &[new(icon)]);
        w.request(icon, "set_name", &[s(name)]);
        w.request(9, "set_icon", &[o(toplevel), o(icon)]);
        w.request(icon, "destroy", &[]);
    }
    w.server();
    w.client();
    let asked = w.restart();
    let position = |what: &str| asked.iter().position(|l| l.contains(what)).unwrap_or_else(|| panic!("{what}: {asked:#?}"));
    let made = |id| position(&format!("get_toplevel(new @{})", w.on_server(id)));
    assert!(made(13) < made(17), "{asked:#?}");
    let icons: Vec<&String> = asked.iter().filter(|l| l.contains("set_icon")).collect();
    assert_eq!(icons.len(), 2, "{asked:#?}");
    assert!(position("set_icon") > made(17), "{asked:#?}");
    for toplevel in [13, 17] {
        assert!(icons.iter().any(|l| l.contains(&format!("set_icon(@{}, @", w.on_server(toplevel)))), "{asked:#?}");
    }
}

#[test]
fn an_icon_goes_with_its_window() {
    let mut w = World::new();
    w.bind(9, "xdg_toplevel_icon_manager_v1");
    w.request(4, "create_pool", &[new(10), fd(), n(100)]);
    w.window_at(11, 10);
    w.request(9, "create_icon", &[new(15)]);
    w.request(9, "set_icon", &[o(13), o(15)]);
    w.request(13, "destroy", &[]);
    w.request(12, "destroy", &[]);
    w.server();
    w.client();
    let asked = w.restart();
    assert!(!asked.iter().any(|l| l.contains("set_icon") || l.contains("get_toplevel")), "{asked:#?}");
}

#[test]
fn destroyed_objects_that_others_need_come_back_for_a_moment() {
    let mut w = World::new();
    w.window();
    w.request(12, "resize", &[n(200)]);
    w.request(12, "destroy", &[]);
    w.request(13, "destroy", &[]);
    w.server();
    w.client();
    // The ids of both are used again.
    w.request(3, "create_region", &[new(12)]);
    w.request(12, "add", &[n(0), n(0), n(5), n(5)]);
    w.request(9, "set_opaque_region", &[o(12)]);
    w.request(12, "destroy", &[]);
    w.server();
    w.client();
    w.request(3, "create_surface", &[new(12)]);
    let asked = w.restart();
    let position = |what: &str| asked.iter().position(|l| l.contains(what)).unwrap_or_else(|| panic!("{what}: {asked:#?}"));
    assert!(position("wl_region") < position("set_opaque_region"), "{asked:#?}");
    assert!(position("set_opaque_region") < position("create_surface(new @14)"), "{asked:#?}");
    w.configure(1);
    let shown = w.server();
    let pool = shown.iter().position(|l| l.contains("create_pool") && l.ends_with("fd, 200)")).expect("with its last size");
    let attach = shown.iter().position(|l| l.contains("attach")).unwrap();
    assert!(pool < attach, "{shown:#?}");
    // The region and the pool have done their duty, the buffer is still shown.
    assert!(shown.iter().any(|l| l.starts_with("wl_region") && l.contains("destroy")), "{shown:#?}");
    assert!(shown.iter().any(|l| l.starts_with("wl_shm_pool") && l.contains("destroy")), "{shown:#?}");
    assert!(!shown.iter().any(|l| l.starts_with("wl_buffer")), "{shown:#?}");
    // Until the client shows something else.
    w.request(9, "attach", &[o(0), n(0), n(0)]);
    w.request(9, "commit", &[]);
    assert!(w.server().iter().any(|l| l.starts_with("wl_buffer") && l.contains("destroy")));
}

#[test]
fn menus_close() {
    let mut w = World::new();
    w.window();
    w.request(3, "create_surface", &[new(14)]);
    w.request(5, "get_xdg_surface", &[new(15), o(14)]);
    w.request(5, "create_positioner", &[new(16)]);
    w.request(15, "get_popup", &[new(17), o(10), o(16)]);
    w.request(14, "commit", &[]);
    w.server();
    let asked = w.restart();
    assert!(!asked.iter().any(|l| l.contains("get_popup")), "{asked:#?}");
    assert_eq!(w.client(), ["xdg_popup@17.popup_done()"]);
    // The client takes the menu apart; its ids are free without the compositor.
    w.configure(1);
    w.server();
    w.request(17, "destroy", &[]);
    w.request(15, "destroy", &[]);
    assert_eq!(w.server(), [""; 0]);
    w.request(3, "create_region", &[new(17)]);
    assert_eq!(w.server().len(), 1);
}

#[test]
fn focus_and_buffers_are_given_back() {
    let mut w = World::new();
    w.window();
    w.request(12, "create_buffer", &[new(14), n(0), n(5), n(5), n(20), n(0)]);
    w.request(9, "attach", &[o(14), n(0), n(0)]);
    w.request(9, "commit", &[]);
    w.request(6, "get_pointer", &[new(15)]);
    w.request(6, "get_keyboard", &[new(16)]);
    w.server();
    w.event(15, "enter", &[n(3), o(9), n(0), n(0)]);
    w.event(16, "enter", &[n(3), o(9), Arg::Array(vec![])]);
    w.client();
    w.restart();
    let mut heard = w.client();
    heard.sort();
    assert_eq!(
        heard,
        [
            "wl_buffer@13.release()",
            "wl_keyboard@16.leave(3, @9)",
            "wl_pointer@15.frame()",
            "wl_pointer@15.leave(3, @9)",
        ],
        "buffer 14 is still shown"
    );
}

fn keymap(text: &str) -> Arg {
    use std::io::Write;
    let fd = rustix::fs::memfd_create("keymap", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let mut file = std::fs::File::from(fd);
    file.write_all(text.as_bytes()).unwrap();
    Arg::Fd(Rc::new(file.into()))
}

#[test]
fn the_same_keymap_is_not_sent_again() {
    let mut w = World::new();
    w.request(6, "get_keyboard", &[new(9)]);
    w.server();
    let us = "xkb_keymap { xkb_symbols { include \"us\" }; };";
    let pl = "xkb_keymap { xkb_symbols { include \"pl\" }; };";
    let size = us.len() as u32;
    w.event(9, "keymap", &[n(1), keymap(us), n(size)]);
    assert_eq!(w.client(), ["wl_keyboard@9.keymap(1, fd, 45)"]);
    w.restart();
    let keyboard = w.on_server(9);
    w.event(keyboard, "keymap", &[n(1), keymap(us), n(size)]);
    w.event(keyboard, "repeat_info", &[n(25), n(600)]);
    assert_eq!(w.client(), ["wl_keyboard@9.repeat_info(25, 600)"], "the client has it");
    // What one compositor sends is new.
    w.event(keyboard, "keymap", &[n(1), keymap(pl), n(size)]);
    w.event(keyboard, "keymap", &[n(1), keymap(us), n(size)]);
    assert_eq!(w.client().len(), 2);

    w.restart();
    let keyboard = w.on_server(9);
    w.event(keyboard, "keymap", &[n(1), keymap(pl), n(size)]);
    assert_eq!(w.client().len(), 1, "another one");
    w.restart();
    let keyboard = w.on_server(9);
    w.event(keyboard, "keymap", &[n(1), keymap(pl), n(size + 1)]);
    assert_eq!(w.client().len(), 1, "one that cannot be read whole");

    w.request(6, "get_keyboard", &[new(10)]);
    w.server();
    w.event(w.on_server(10), "keymap", &[n(1), keymap(us), n(size)]);
    assert_eq!(w.client(), ["wl_keyboard@10.keymap(1, fd, 45)"], "a new keyboard");
}

#[test]
fn a_destroyed_surface_is_not_mentioned_again() {
    let mut w = World::new();
    w.request(3, "create_surface", &[new(9)]);
    w.request(6, "get_pointer", &[new(10)]);
    w.server();
    w.event(10, "enter", &[n(3), o(9), n(0), n(0)]);
    w.client();
    w.request(9, "destroy", &[]);
    w.server();
    w.client();
    w.restart();
    assert_eq!(w.client(), [""; 0]);
}

#[test]
fn the_clipboard_survives() {
    let mut w = World::new();
    w.request(7, "create_data_source", &[new(9)]);
    w.request(9, "offer", &[s("text/plain")]);
    w.request(9, "offer", &[s("text/html")]);
    w.request(7, "get_data_device", &[new(10), o(6)]);
    w.request(10, "set_selection", &[o(9), n(5)]);
    w.server();
    let asked = w.restart();
    let offered: Vec<_> = asked.iter().filter(|l| l.starts_with("ext_data_control_source_v1")).collect();
    assert_eq!(offered.len(), 2, "{asked:#?}");
    assert!(asked.iter().any(|l| l.contains("ext_data_control_device_v1") && l.contains("set_selection(@")), "{asked:#?}");
    let source = w.id_of("ext_data_control_source_v1");
    w.event(source, "send", &[s("text/plain"), fd()]);
    assert_eq!(w.client(), ["wl_data_source@9.send(\"text/plain\", fd)"]);
    w.event(source, "cancelled", &[]);
    assert_eq!(w.client(), ["wl_data_source@9.cancelled()"]);
}

#[test]
fn a_drag_ends() {
    let mut w = World::new();
    w.window();
    w.request(7, "get_data_device", &[new(14), o(6)]);
    w.request(7, "create_data_source", &[new(15)]);
    w.request(3, "create_surface", &[new(16)]);
    w.request(14, "start_drag", &[o(15), o(9), o(16), n(5)]);
    w.server();
    w.event(14, "data_offer", &[new(SERVER_IDS)]);
    w.event(14, "enter", &[n(6), o(9), n(0), n(0), o(SERVER_IDS)]);
    w.client();
    let asked = w.restart();
    assert!(!asked.iter().any(|l| l.contains("start_drag")), "{asked:#?}");
    let mut heard = w.client();
    heard.retain(|l| l.starts_with("wl_data"));
    assert_eq!(heard, ["wl_data_source@15.cancelled()", "wl_data_device@14.leave()"], "both as the source and as the target");
    w.restart();
    assert!(!w.client().iter().any(|l| l.starts_with("wl_data")), "only once");
}

#[test]
fn who_wants_all_keys_asks_again() {
    let mut w = World::new();
    w.window();
    w.bind(14, "zwp_keyboard_shortcuts_inhibit_manager_v1");
    w.request(14, "inhibit_shortcuts", &[new(15), o(9), o(6)]);
    w.server();
    w.event(15, "active", &[]);
    w.client();
    let asked = w.restart();
    assert!(asked.iter().any(|l| l.contains("inhibit_shortcuts")), "{asked:#?}");
    assert!(w.client().contains(&"zwp_keyboard_shortcuts_inhibitor_v1@15.inactive()".into()), "until the new one says so");
}

#[test]
fn an_x11_keyboard_grab_goes_on() {
    let mut w = World::new();
    w.window();
    w.bind(14, "zwp_xwayland_keyboard_grab_manager_v1");
    w.request(14, "grab_keyboard", &[new(15), o(9), o(6)]);
    w.server();
    assert!(w.restart().iter().any(|l| l.contains("grab_keyboard")));
    w.request(15, "destroy", &[]);
    assert!(w.server().iter().any(|l| l.starts_with("zwp_xwayland_keyboard_grab_v1") && l.contains("destroy")));
}

#[test]
fn text_fields_start_over() {
    let mut w = World::new();
    w.window();
    w.bind(14, "zwp_text_input_manager_v3");
    w.request(14, "get_text_input", &[new(15), o(6)]);
    w.server();
    w.event(15, "enter", &[o(9)]);
    for _ in 0..3 {
        w.request(15, "enable", &[]);
        w.request(15, "commit", &[]);
    }
    w.server();
    w.event(15, "done", &[n(3)]);
    w.client();
    let asked = w.restart();
    assert!(!asked.iter().any(|l| l.contains("enable")), "{asked:#?}");
    w.configure(1);
    assert!(w.client().contains(&"zwp_text_input_v3@15.leave(@9)".into()));
    // The new compositor counts from the start, the client goes on.
    let (field, surface) = (w.on_server(15), w.on_server(9));
    w.event(field, "enter", &[o(surface)]);
    w.request(15, "enable", &[]);
    w.request(15, "commit", &[]);
    w.event(field, "done", &[n(1)]);
    assert_eq!(w.client(), ["zwp_text_input_v3@15.enter(@9)", "zwp_text_input_v3@15.done(4)"]);
}

#[test]
fn an_input_method_starts_over() {
    let mut w = World::new();
    w.bind(9, "zwp_input_method_manager_v2");
    w.bind(10, "zwp_virtual_keyboard_manager_v1");
    w.request(9, "get_input_method", &[o(6), new(11)]);
    w.request(10, "create_virtual_keyboard", &[o(6), new(12)]);
    w.request(11, "grab_keyboard", &[new(13)]);
    w.request(12, "keymap", &[n(1), fd(), n(100)]);
    w.request(12, "key", &[n(0), n(30), n(1)]);
    w.server();
    w.event(11, "activate", &[]);
    w.event(11, "done", &[]);
    w.client();
    let asked = w.restart();
    assert!(asked.iter().any(|l| l.contains("grab_keyboard")), "{asked:#?}");
    assert!(asked.iter().any(|l| l.contains("keymap(1, fd, 100)")), "or its next key would be an error: {asked:#?}");
    assert!(!asked.iter().any(|l| l.contains(".key(")), "{asked:#?}");
    assert_eq!(w.client(), ["zwp_input_method_v2@11.deactivate()", "zwp_input_method_v2@11.done()"]);
    // That makes two for the client and none for the new compositor.
    let input_method = w.on_server(11);
    w.event(input_method, "activate", &[]);
    w.event(input_method, "done", &[]);
    w.request(11, "commit_string", &[s("text")]);
    w.request(11, "commit", &[n(3)]);
    let last = w.server().pop().unwrap();
    assert!(last.ends_with(".commit(1)"), "{last}");
}

#[test]
fn a_second_input_method_stays_useless() {
    let mut w = World::new();
    w.bind(9, "zwp_input_method_manager_v2");
    w.request(9, "get_input_method", &[o(6), new(10)]);
    w.server();
    w.event(10, "unavailable", &[]);
    assert_eq!(w.client(), ["zwp_input_method_v2@10.unavailable()"]);
    let asked = w.restart();
    assert!(!asked.iter().any(|l| l.contains("get_input_method")), "{asked:#?}");
    w.request(10, "destroy", &[]);
    assert_eq!(w.server(), [""; 0]);
}

#[test]
fn ids_stay_apart_after_a_restart() {
    let mut w = World::new();
    // The client has used ids that are free now, so the new compositor's ids differ from here on.
    w.request(3, "create_region", &[new(9)]);
    w.request(3, "create_surface", &[new(10)]);
    w.request(9, "destroy", &[]);
    w.server();
    w.client();
    w.restart();
    w.request(10, "frame", &[new(9)]);
    w.request(10, "commit", &[]);
    let asked = w.server();
    let callback = w.id_of("wl_callback");
    assert_eq!(asked.len(), 2);
    w.event(callback, "done", &[n(1)]);
    assert_eq!(w.client(), ["wl_callback@9.done(1)"]);
    w.event(1, "delete_id", &[n(callback)]);
    w.request(10, "frame", &[new(9)]);
    assert_eq!(w.server().len(), 1);
}

#[test]
fn a_second_restart_works_like_the_first() {
    let mut w = World::new();
    w.window();
    for _ in 0..3 {
        w.restart();
        w.configure(1);
        let shown = w.server();
        assert!(shown.iter().any(|l| l.contains("attach(@")), "{shown:#?}");
        w.client();
    }
}

#[test]
fn a_missing_global_takes_its_objects_along() {
    let mut w = World::new();
    w.request(7, "create_data_source", &[new(9)]);
    w.server();
    w.objects = HashMap::from([(1, WlDisplay::interface())]);
    w.connection.restart();
    w.server();
    w.announce(&GLOBALS[..4]);
    w.synchronized(3);
    let asked = w.server();
    assert!(!asked.iter().any(|l| l.contains("data")), "{asked:#?}");
    assert_eq!(w.client(), [5, 6].map(|name| format!("wl_registry@2.global_remove({name})")));
    w.request(9, "offer", &[s("text/plain")]);
    assert_eq!(w.server(), [""; 0]);
}

/// A monitor that falls asleep disconnects and comes back as another global.
#[test]
fn a_monitor_that_was_unplugged_stays_silent() {
    let mut w = World::new();
    w.more.push((30, "wl_output", 4));
    w.announce(&[(30, "wl_output", 4)]);
    w.request(2, "bind", &[n(30), s("wl_output"), n(4), new(9)]);
    w.server();
    w.client();
    w.event(2, "global_remove", &[n(30)]);
    w.more = vec![(31, "wl_output", 4)];
    w.announce(&w.more.clone());
    assert_eq!(w.client(), ["wl_registry@2.global_remove(30)", r#"wl_registry@2.global(31, "wl_output", 4)"#]);
    w.request(2, "bind", &[n(31), s("wl_output"), n(4), new(10)]);
    w.server();

    for _ in 0..2 {
        let asked = w.restart();
        let outputs: Vec<_> = asked.iter().filter(|l| l.contains("wl_output")).collect();
        assert_eq!(outputs.len(), 1, "only the one that is plugged in is bound again: {asked:#?}");
        assert!(!w.client().iter().any(|l| l.contains("global")), "for the client nothing changed");
        let output = w.on_server(10);
        w.event(output, "scale", &[n(2)]);
        assert_eq!(w.client(), ["wl_output@10.scale(2)"]);
    }
    // The client may still let go of the old one.
    w.request(9, "release", &[]);
    assert_eq!(w.server(), [""; 0]);
    w.client();
    assert!(w.connection.client.get(9).is_none(), "its id is free again");
}

#[test]
fn explicit_sync_goes_with_the_contents() {
    const SYNC: (u32, &str, u32) = (7, "wp_linux_drm_syncobj_manager_v1", 1);
    let mut w = World::new();
    w.announce(&[SYNC]);
    w.window();
    w.request(2, "bind", &[n(7), s(SYNC.1), n(1), new(14)]);
    w.request(14, "get_surface", &[new(15), o(9)]);
    w.request(14, "import_timeline", &[new(16), fd()]);
    w.request(14, "import_timeline", &[new(17), fd()]);
    for (timeline, point) in [(17, 8), (16, 4)] {
        w.request(15, "set_acquire_point", &[o(16), n(0), n(point - 1)]);
        w.request(15, "set_release_point", &[o(timeline), n(0), n(point)]);
        w.request(9, "attach", &[o(13), n(0), n(0)]);
        w.request(9, "commit", &[]);
    }
    w.server();

    w.objects = HashMap::from([(1, WlDisplay::interface())]);
    w.connection.restart();
    w.server();
    w.announce(&GLOBALS);
    w.announce(&[SYNC]);
    w.synchronized(3);
    let asked = w.server();
    assert!(!asked.iter().any(|l| l.contains("_point")), "without contents that is an error: {asked:#?}");
    w.configure(1);
    let shown = w.server();
    let position = |what: &str| shown.iter().position(|l| l.contains(what)).unwrap_or_else(|| panic!("{what}: {shown:#?}"));
    assert!(position("attach") < position("set_release_point") && position("set_release_point") < position("commit"));
    // The client gets back the buffer it waits for, but not the one on screen.
    let mut points: Vec<u64> = w.connection.signals.iter().map(|(_, point)| *point).collect();
    points.sort();
    assert_eq!(points, [3, 8]);
}

#[test]
fn a_registry_destroyed_through_wl_fixes_stays_gone() {
    let mut w = World::new();
    w.request(1, "get_registry", &[new(9)]);
    w.server();
    w.bind(10, "wl_fixes");
    w.request(10, "destroy_registry", &[o(9)]);
    assert_eq!(w.server(), ["wl_fixes@10.destroy_registry(@9)"]);
    w.event(1, "delete_id", &[n(9)]);
    assert!(w.connection.client.get(9).is_none(), "the id is free again");
    let asked = w.restart();
    assert!(!asked.iter().any(|m| m.contains("get_registry")), "{asked:?}");
    // The id can be used again (the new compositor has its own for it).
    w.request(1, "get_registry", &[new(9)]);
    assert_eq!(w.server().len(), 1);
    assert!(w.connection.client.get(9).is_some_and(|r| r.is("wl_registry")));
}

#[test]
fn a_sandbox_socket_stays_with_the_keeper() {
    let mut w = World::new();
    w.bind(9, "wp_security_context_manager_v1");
    w.request(9, "create_listener", &[new(10), fd(), fd()]);
    w.request(10, "set_sandbox_engine", &[s("org.flatpak")]);
    w.request(10, "set_app_id", &[s("org.gimp.GIMP")]);
    w.request(10, "commit", &[]);
    assert_eq!(w.server(), Vec::<String>::new(), "ri3 hears nothing of it, nor gets the descriptors");
    let sandboxes = std::mem::take(&mut w.connection.sandboxes);
    assert_eq!(sandboxes.len(), 1);
    assert_eq!(sandboxes[0].sandbox.app_id.as_deref(), Some("org.gimp.GIMP"));
    assert_eq!(sandboxes[0].sandbox.engine.as_deref(), Some("org.flatpak"));
    w.request(10, "destroy", &[]);
    assert_eq!(w.server(), Vec::<String>::new());
    assert!(w.connection.client.get(10).is_none(), "the client may use the id again");
    let asked = w.restart();
    assert!(!asked.iter().any(|m| m.contains("security_context_v1")), "{asked:?}");
}

#[test]
fn replaced_session_does_not_get_a_second_replaced_on_restart() {
    let mut w = World::new();
    w.bind(9, "xdg_session_manager_v1");
    w.request(9, "get_session", &[new(10), n(1), Arg::Str(None)]);
    w.server();
    let server_session = w.on_server(10);
    w.event(server_session, "created", &[s("sess-1")]);
    w.event(server_session, "replaced", &[]);
    assert_eq!(w.client(), [r#"xdg_session_v1@10.created("sess-1")"#, "xdg_session_v1@10.replaced()"]);

    // After a restart the keeper must not emit a second `replaced` on the already-replaced session.
    w.restart();
    let events = w.client();
    assert!(
        !events.iter().any(|e| e.contains("replaced")),
        "duplicate replaced emitted on restart: {events:?}"
    );
}

#[test]
fn destroyed_only_registry_still_restores_window() {
    let mut w = World::new();
    w.bind(9, "wl_fixes");
    w.request(4, "create_pool", &[new(10), fd(), n(100)]);
    w.window_at(11, 10);
    // Destroy the only registry after binding globals.
    w.request(9, "destroy_registry", &[o(2)]);
    w.server();
    w.event(1, "delete_id", &[n(2)]);
    assert!(w.connection.client.get(2).is_none());

    w.objects = HashMap::from([(1, WlDisplay::interface())]);
    w.connection.restart();
    let initial = w.server();
    assert!(initial.iter().any(|m| m.contains("get_registry")), "keeper must query globals: {initial:?}");
    let callback = w.id_of("wl_callback");
    let globals: Vec<_> = GLOBALS.iter().chain(&w.more).map(|(name, i, v)| (name + 100, *i, *v)).collect();
    w.announce(&globals);
    w.synchronized(callback);
    let asked = w.server();
    assert!(asked.iter().any(|m| m.contains("get_toplevel")), "window must be recreated: {asked:?}");
    assert!(!w.connection.is_live(), "waiting for configure");
    w.event(w.on_server(12), "configure", &[n(99)]);
    let shown = w.server();
    assert!(shown.iter().any(|m| m.contains("ack_configure(99)")), "{shown:?}");
    assert!(w.connection.is_live());
}

#[test]
fn destroyed_toplevel_does_not_wait_for_configure() {
    let mut w = World::new();
    w.window();
    // Client destroys the xdg_toplevel role while keeping the xdg_surface and wl_surface alive.
    w.request(11, "destroy", &[]);
    w.server();
    w.client();
    let asked = w.restart();
    assert!(!asked.iter().any(|m| m.contains("get_toplevel")), "{asked:?}");
    assert!(w.connection.is_live(), "roleless xdg_surface must not block restoration waiting for configure");
}

#[test]
fn uncommitted_sync_points_do_not_attach_to_previous_buffer() {
    const SYNC: (u32, &str, u32) = (7, "wp_linux_drm_syncobj_manager_v1", 1);
    let mut w = World::new();
    w.announce(&[SYNC]);
    w.window();
    w.request(2, "bind", &[n(7), s(SYNC.1), n(1), new(14)]);
    w.request(14, "get_surface", &[new(15), o(9)]);
    w.request(14, "import_timeline", &[new(16), fd()]);
    // Frame 1 committed with acquire=3, release=4.
    w.request(15, "set_acquire_point", &[o(16), n(0), n(3)]);
    w.request(15, "set_release_point", &[o(16), n(0), n(4)]);
    w.request(9, "attach", &[o(13), n(0), n(0)]);
    w.request(9, "commit", &[]);
    w.server();
    // Frame 2 starts preparing (sets acquire=5, release=6) but does NOT commit before restart.
    w.request(15, "set_acquire_point", &[o(16), n(0), n(5)]);
    w.request(15, "set_release_point", &[o(16), n(0), n(6)]);
    w.server();

    w.objects = HashMap::from([(1, WlDisplay::interface())]);
    w.connection.restart();
    w.server();
    w.announce(&GLOBALS);
    w.announce(&[SYNC]);
    w.synchronized(3);
    w.server();
    w.configure(1);
    let shown = w.server();
    let commit_pos = shown.iter().position(|l| l.contains("wl_surface") && l.contains(".commit(")).unwrap();
    let before_commit = &shown[..commit_pos];
    let after_commit = &shown[commit_pos + 1..];
    assert!(before_commit.iter().any(|l| l.contains("set_acquire_point") && l.contains(", 0, 3)")), "{shown:#?}");
    assert!(!before_commit.iter().any(|l| l.contains("set_acquire_point") && l.contains(", 0, 5)")), "{shown:#?}");
    assert!(after_commit.iter().any(|l| l.contains("set_acquire_point") && l.contains(", 0, 5)")), "{shown:#?}");
    assert!(after_commit.iter().any(|l| l.contains("set_release_point") && l.contains(", 0, 6)")), "{shown:#?}");
}

#[test]
fn window_hidden_by_null_buffer_stays_hidden_across_restart() {
    let mut w = World::new();
    w.window();
    // Hide the window by attaching a null buffer and committing.
    w.request(9, "attach", &[o(0), n(0), n(0)]);
    w.request(9, "commit", &[]);
    w.server();
    w.client();

    let asked = w.restart();
    assert!(asked.iter().any(|l| l.contains("get_toplevel")), "object still exists: {asked:#?}");
    assert!(!asked.iter().any(|l| l.contains(".commit(")), "hidden window must not be committed on restart: {asked:#?}");
    assert!(w.connection.is_live(), "hidden window must not wait for configure");

    // Showing the window again after the restart works like a fresh initial commit.
    w.request(9, "commit", &[]);
    let shown = w.server();
    assert!(shown.iter().any(|l| l.contains(".commit(")), "{shown:#?}");
}

/// What a client draws while the compositor has not given its window a size since the restart.
fn draw(w: &mut World, surface: u32, pool: u32, buffer: u32) {
    w.request(pool, "create_buffer", &[new(buffer), n(0), n(5), n(5), n(20), n(0)]);
    w.request(surface, "attach", &[o(buffer), n(0), n(0)]);
    w.request(surface, "damage_buffer", &[n(0), n(0), n(5), n(5)]);
    w.request(surface, "commit", &[]);
}

/// The keeper answers the late size in the client's place and shows what the client drew last.
fn shown_late(w: &World, shell: u32, serial: u32, surface: u32, buffer: u32) -> [String; 4] {
    let (shell, surface, buffer) = (w.on_server(shell), w.on_server(surface), w.on_server(buffer));
    let name = w.objects[&shell].name;
    [
        format!("{name}@{shell}.ack_configure({serial})"),
        format!("wl_surface@{surface}.attach(@{buffer}, 0, 0)"),
        format!("wl_surface@{surface}.damage_buffer(0, 0, 2147483647, 2147483647)"),
        format!("wl_surface@{surface}.commit()"),
    ]
}

#[test]
fn a_window_draws_only_once_it_has_a_size_that_came_late() {
    let mut w = World::new();
    w.window();
    w.restart();
    // The compositor does not answer within a second. The client has had its size since before the restart.
    w.connection.stop_waiting();
    assert!(w.connection.is_live());
    assert_eq!(w.server(), [""; 0], "without a size there is nothing to show yet");
    draw(&mut w, 9, 12, 14);
    let sent = w.server();
    // Contents on a window without an answered size end the client (`must ack the initial configure before attaching
    // buffer`).
    assert!(!sent.iter().any(|l| l.contains(".attach(")), "{sent:#?}");
    assert_eq!(w.client(), ["wl_buffer@13.release()"], "ri3 has never seen the picture from before the restart");
    w.configure(1);
    assert_eq!(w.server(), shown_late(&w, 10, 1, 9, 14));
    assert_eq!(w.client(), ["xdg_toplevel@11.configure(640, 480, array)", "xdg_surface@10.configure(1)"]);
    // The compositor heard the answer already, and from now on the client's pictures go straight through.
    w.request(10, "ack_configure", &[n(1)]);
    assert_eq!(w.server(), [""; 0]);
    w.request(9, "attach", &[o(13), n(0), n(0)]);
    w.request(9, "commit", &[]);
    let surface = w.on_server(9);
    assert_eq!(w.server(), [format!("wl_surface@{surface}.attach(@{}, 0, 0)", w.on_server(13)), format!("wl_surface@{surface}.commit()")]);
}

#[test]
fn a_panel_that_gets_its_size_late_may_go_on_drawing() {
    // ri3-bar was ended on 2026-12-20: ri3 restarted while the session was locked and the monitor off, gave the bar its
    // size a moment after the keeper had stopped waiting for it, and the bar's next picture got there first.
    let mut w = World::new();
    w.bind(9, "zwlr_layer_shell_v1");
    w.request(3, "create_surface", &[new(10)]);
    w.request(9, "get_layer_surface", &[new(11), o(10), o(0), n(2), s("i3bar")]);
    w.request(11, "set_size", &[n(0), n(23)]);
    w.request(11, "set_anchor", &[n(13)]);
    w.request(10, "commit", &[]);
    w.server();
    w.event(11, "configure", &[n(5), n(1280), n(23)]);
    w.request(11, "ack_configure", &[n(5)]);
    w.request(4, "create_pool", &[new(12), fd(), n(100)]);
    draw(&mut w, 10, 12, 13);
    w.server();
    w.client();
    w.restart();
    w.connection.stop_waiting();
    // It reconnects to ri3's IPC and draws, and then the clock moves on.
    draw(&mut w, 10, 12, 14);
    draw(&mut w, 10, 12, 15);
    let sent = w.server();
    assert!(!sent.iter().any(|l| l.contains(".attach(")), "{sent:#?}");
    assert_eq!(w.client(), ["wl_buffer@13.release()", "wl_buffer@14.release()"]);
    w.event(w.on_server(11), "configure", &[n(1), n(1280), n(23)]);
    assert_eq!(w.server(), shown_late(&w, 11, 1, 10, 15));
    assert_eq!(w.client(), ["zwlr_layer_surface_v1@11.configure(1, 1280, 23)"]);
    w.request(11, "ack_configure", &[n(1)]);
    assert_eq!(w.server(), [""; 0]);
}

#[test]
fn a_lock_screen_that_gets_its_size_late_does_not_commit_before() {
    let mut w = World::new();
    w.bind(9, "wl_output");
    w.bind(10, "ext_session_lock_manager_v1");
    w.request(10, "lock", &[new(11)]);
    w.request(3, "create_surface", &[new(12)]);
    w.request(11, "get_lock_surface", &[new(13), o(12), o(9)]);
    w.server();
    w.event(11, "locked", &[]);
    w.event(13, "configure", &[n(5), n(1280), n(720)]);
    w.request(13, "ack_configure", &[n(5)]);
    w.request(4, "create_pool", &[new(14), fd(), n(100)]);
    draw(&mut w, 12, 14, 15);
    w.server();
    w.client();
    w.restart();
    w.connection.stop_waiting();
    // A lock screen may not even commit before it has a size.
    draw(&mut w, 12, 14, 16);
    let sent = w.server();
    assert!(!sent.iter().any(|l| l.contains(".attach(") || l.contains(".commit(")), "{sent:#?}");
    w.event(w.on_server(13), "configure", &[n(1), n(1280), n(720)]);
    assert_eq!(w.server(), shown_late(&w, 13, 1, 12, 16));
}

#[test]
fn sync_points_wait_with_the_contents_for_a_late_size() {
    const SYNC: (u32, &str, u32) = (7, "wp_linux_drm_syncobj_manager_v1", 1);
    let mut w = World::new();
    w.announce(&[SYNC]);
    w.window();
    w.request(2, "bind", &[n(7), s(SYNC.1), n(1), new(14)]);
    w.request(14, "get_surface", &[new(15), o(9)]);
    w.request(14, "import_timeline", &[new(16), fd()]);
    w.server();
    w.objects = HashMap::from([(1, WlDisplay::interface())]);
    w.connection.restart();
    w.server();
    w.announce(&GLOBALS);
    w.announce(&[SYNC]);
    w.synchronized(3);
    w.server();
    w.connection.stop_waiting();
    for (point, buffer) in [(1, 17), (3, 18)] {
        w.request(15, "set_acquire_point", &[o(16), n(0), n(point)]);
        w.request(15, "set_release_point", &[o(16), n(0), n(point + 1)]);
        draw(&mut w, 9, 12, buffer);
    }
    let sent = w.server();
    // Points without contents are an error too.
    assert!(!sent.iter().any(|l| l.contains("_point") || l.contains(".attach(")), "{sent:#?}");
    // The first picture is given back without ever reaching the compositor.
    assert_eq!(w.connection.signals.iter().map(|(_, point)| *point).collect::<Vec<_>>(), [2]);
    w.configure(1);
    let shown = w.server();
    let position = |what: &str| shown.iter().position(|l| l.contains(what)).unwrap_or_else(|| panic!("{what}: {shown:#?}"));
    assert!(position("ack_configure") < position("attach"), "{shown:#?}");
    assert!(position("attach") < position("set_acquire_point") && position("set_release_point") < position(".commit("), "{shown:#?}");
}

#[test]
fn a_picture_destroyed_while_its_size_is_late_is_still_shown() {
    let mut w = World::new();
    w.window();
    w.restart();
    w.connection.stop_waiting();
    draw(&mut w, 9, 12, 14);
    let buffer = w.on_server(14);
    // Allowed while the compositor has not given it back, as long as its memory stays as it is.
    w.request(14, "destroy", &[]);
    let sent = w.server();
    assert!(!sent.iter().any(|l| l.starts_with("wl_buffer")), "ri3 has not seen it yet: {sent:#?}");
    w.request(12, "create_buffer", &[new(14), n(0), n(5), n(5), n(20), n(0)]);
    w.server();
    w.configure(1);
    let shown = w.server();
    assert!(shown.contains(&format!("wl_surface@{}.attach(@{buffer}, 0, 0)", w.on_server(9))), "{shown:#?}");
    // Until the client shows something else.
    w.request(9, "attach", &[o(14), n(0), n(0)]);
    w.request(9, "commit", &[]);
    assert!(w.server().contains(&format!("wl_buffer@{buffer}.destroy()")));
}

#[test]
fn pictures_replaced_while_the_size_is_late_are_given_back() {
    let mut w = World::new();
    w.window();
    w.restart();
    w.client();
    w.connection.stop_waiting();
    draw(&mut w, 9, 12, 14);
    assert_eq!(w.client(), ["wl_buffer@13.release()"], "the one shown before the restart");
    draw(&mut w, 9, 12, 15);
    assert_eq!(w.client(), ["wl_buffer@14.release()"]);
    w.server();
    w.configure(1);
    assert_eq!(w.server(), shown_late(&w, 10, 1, 9, 15));
}

/// A window (see [`World::window`]) that plays a video: presentation feedback (14) and an output (15).
fn video() -> World {
    let mut w = World::new();
    w.window();
    w.bind(14, "wp_presentation");
    w.bind(15, "wl_output");
    w
}

/// The client's next picture: buffer 13 again, its frame callback `callback` and its feedback `feedback`.
fn picture(w: &mut World, callback: u32, feedback: u32) {
    w.request(9, "attach", &[o(13), n(0), n(0)]);
    w.request(9, "damage_buffer", &[n(0), n(0), n(100), n(100)]);
    w.request(9, "frame", &[new(callback)]);
    w.request(14, "feedback", &[o(9), new(feedback)]);
    w.request(9, "commit", &[]);
}

#[test]
fn the_messages_of_a_picture_pass_with_their_ids() {
    let mut w = video();
    picture(&mut w, 16, 17);
    assert_eq!(
        w.server(),
        [
            "wl_surface@9.attach(@13, 0, 0)",
            "wl_surface@9.damage_buffer(0, 0, 100, 100)",
            "wl_surface@9.frame(new @16)",
            "wp_presentation@14.feedback(@9, new @17)",
            "wl_surface@9.commit()",
        ]
    );
    w.event(13, "release", &[]);
    w.event(16, "done", &[n(42)]);
    w.event(17, "sync_output", &[o(15)]);
    w.event(17, "presented", &[n(0), n(1), n(2), n(3), n(4), n(5), n(6)]);
    assert_eq!(
        w.client(),
        [
            "wl_buffer@13.release()",
            "wl_callback@16.done(42)",
            "wp_presentation_feedback@17.sync_output(@15)",
            "wp_presentation_feedback@17.presented(0, 1, 2, 3, 4, 5, 6)",
        ]
    );
    // A second release of the same picture (after a restart the compositor may release what the client has back) is
    // not passed on.
    w.event(13, "release", &[]);
    assert!(w.client().is_empty());
    // The ids are free on both sides once the compositor says so.
    w.event(1, "delete_id", &[n(16)]);
    w.event(1, "delete_id", &[n(17)]);
    assert!(w.connection.client.get(16).is_none() && w.connection.client.get(17).is_none());
    let mut freed = Vec::new();
    read(&std::mem::take(&mut w.connection.to_client), |id, opcode, body, _| freed.push((id, opcode, body.to_vec())));
    assert_eq!(freed, [(1, DELETE_ID, 16u32.to_ne_bytes().to_vec()), (1, DELETE_ID, 17u32.to_ne_bytes().to_vec())]);
    assert_eq!(WlDisplay::interface().events[usize::from(DELETE_ID)].name, "delete_id");
    // And can be taken again.
    picture(&mut w, 16, 17);
    assert_eq!(w.server().len(), 5);
}

#[test]
fn a_video_goes_on_after_a_restart() {
    let mut w = video();
    picture(&mut w, 16, 17);
    w.server();
    let restarted = w.restart();
    // The frame callback the client waits for is made again; its feedback is discarded, as the compositor that was to
    // show the picture is gone.
    assert_eq!(restarted[restarted.len() - 3..], ["wl_registry@2.bind(135, \"wl_output\", 1, new @16)", "wl_surface@10.frame(new @17)", "wl_surface@10.commit()"]);
    assert_eq!(w.client(), ["event 2 for the former @17"]);
    w.configure(1);
    let shown = ["wl_surface@10.attach(@14, 0, 0)", "wl_surface@10.damage_buffer(0, 0, 2147483647, 2147483647)", "wl_surface@10.commit()"];
    assert_eq!(w.server()[1..], shown);
    w.client();
    // Once the new compositor drew it, the client hears of it under its own id.
    w.event(17, "done", &[n(7)]);
    assert_eq!(w.client(), ["wl_callback@16.done(7)"]);
    w.event(1, "delete_id", &[n(17)]);
    // The next picture is translated to the new compositor's ids, the client's ids being free there or not.
    picture(&mut w, 16, 18);
    assert_eq!(
        w.server(),
        [
            "wl_surface@10.attach(@14, 0, 0)",
            "wl_surface@10.damage_buffer(0, 0, 100, 100)",
            "wl_surface@10.frame(new @3)",
            "wp_presentation@15.feedback(@10, new @18)",
            "wl_surface@10.commit()",
        ]
    );
    w.event(3, "done", &[n(8)]);
    w.event(18, "presented", &[n(0), n(1), n(2), n(3), n(4), n(5), n(6)]);
    assert_eq!(w.client(), ["wl_callback@16.done(8)", "wp_presentation_feedback@18.presented(0, 1, 2, 3, 4, 5, 6)"]);
}

#[test]
fn a_picture_with_what_the_client_does_not_have_is_refused() {
    let mut w = video();
    let refused = |w: &mut World, id: u32, name: &str, args: &[Arg]| {
        let interface = w.connection.client.get(id).unwrap().interface;
        let opcode = interface.requests.iter().position(|r| r.name == name).unwrap() as u16;
        let (header, body, mut fds) = message(id, opcode, args);
        w.connection.request(header, &body, &mut fds).unwrap_err()
    };
    assert_eq!(refused(&mut w, 9, "attach", &[o(99), n(0), n(0)]), "wl_surface#9.attach: no object 99");
    assert_eq!(refused(&mut w, 14, "feedback", &[o(99), new(17)]), "wp_presentation#14.feedback: no object 99");
    assert_eq!(refused(&mut w, 9, "frame", &[new(13)]), "wl_surface#9.frame: id 13 is not free");
    assert_eq!(refused(&mut w, 14, "feedback", &[o(9), new(13)]), "wp_presentation#14.feedback: id 13 is not free");
    // Too short: the message ends before its arguments do.
    let (header, body, mut fds) = message(9, 1, &[o(13), n(0)]);
    assert_eq!(w.connection.request(header, &body, &mut fds).unwrap_err(), "wl_surface#9.attach: Argument");
    assert!(w.server().is_empty());
}
