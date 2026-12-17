//! A client that insists on drawing its own titlebar, like Thunderbird: whenever it is told that the compositor draws
//! it, it asks again. Prints how often it was told within a second, for KDE's protocol and for xdg-decoration. A
//! compositor that answers every time keeps both of them busy forever. Used by `tests/e2e/stubborn.sh`.

use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_misc::server_decoration::client::{
    org_kde_kwin_server_decoration as kde, org_kde_kwin_server_decoration_manager as kde_manager,
};

#[derive(Default)]
struct Client {
    kde: u32,
    xdg: u32,
}

impl Dispatch<kde::OrgKdeKwinServerDecoration, ()> for Client {
    fn event(state: &mut Self, decoration: &kde::OrgKdeKwinServerDecoration, event: kde::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let kde::Event::Mode { mode: WEnum::Value(kde::Mode::Server) } = event {
            state.kde += 1;
            decoration.request_mode(kde::Mode::Client);
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, ()> for Client {
    fn event(
        state: &mut Self,
        decoration: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zxdg_toplevel_decoration_v1::{Event, Mode};
        if let Event::Configure { mode: WEnum::Value(Mode::ServerSide) } = event {
            state.xdg += 1;
            decoration.set_mode(Mode::ClientSide);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(_: &mut Self, surface: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(_: &mut Self, base: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Client {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(Client: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(Client: ignore kde_manager::OrgKdeKwinServerDecorationManager);

fn main() {
    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, mut queue) = registry_queue_init::<Client>(&conn).expect("registry");
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).expect("wl_compositor");
    let shell: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).expect("xdg_wm_base");
    let xdg_manager: zxdg_decoration_manager_v1::ZxdgDecorationManagerV1 = globals.bind(&qh, 1..=1, ()).expect("xdg-decoration");
    let manager: kde_manager::OrgKdeKwinServerDecorationManager = globals.bind(&qh, 1..=1, ()).expect("KDE's decoration");

    let surface = compositor.create_surface(&qh, ());
    let toplevel = shell.get_xdg_surface(&surface, &qh, ()).get_toplevel(&qh, ());
    toplevel.set_title("stubborn".into());
    xdg_manager.get_toplevel_decoration(&toplevel, &qh, ()).set_mode(zxdg_toplevel_decoration_v1::Mode::ClientSide);
    manager.create(&surface, &qh, ()).request_mode(kde::Mode::Client);
    surface.commit();

    let mut client = Client::default();
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end {
        queue.roundtrip(&mut client).expect("the connection");
        std::thread::sleep(Duration::from_millis(1));
    }
    println!("told {} times by KDE's protocol, {} times by xdg-decoration", client.kde, client.xdg);
}
