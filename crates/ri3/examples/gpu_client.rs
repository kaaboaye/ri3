//! A window whose buffers come from the GPU with explicit sync, for the `fences` e2e scenario. It can hand over
//! buffers it claims are still being drawn, like a slow game would.
//!
//!     gpu_client TITLE
//!
//! Reads commands on stdin: `color RRGGBB` draws the whole window in a color; after `hold`, buffers are handed
//! over unfinished; `go` finishes them and all later ones. Prints `drew WxH` for every buffer, `did COMMAND` once it
//! carried out a command and, for `released`, how many of them the compositor gave back.
//!
//! `GPU_CLIENT_COMMAND_DELAY_MS` delays each command, as a busy machine can: a resize sent right after `hold` may come
//! first.

use std::io::BufRead;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use smithay::reexports::drm::control::{Device as ControlDevice, syncobj};
use smithay::reexports::drm::{Device, buffer::DrmFourcc};
use smithay::reexports::gbm::{self, BufferObjectFlags};
use smithay_client_toolkit::reexports::calloop::{self, EventLoop, channel};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};
use smithay_client_toolkit::reexports::protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
};
use smithay_client_toolkit::reexports::protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};

/// The GPU's render node.
struct Card(OwnedFd);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl Device for Card {}
impl ControlDevice for Card {}

/// A timeline shared with the compositor.
struct Timeline {
    handle: syncobj::Handle,
    proxy: WpLinuxDrmSyncobjTimelineV1,
}

struct App {
    qh: QueueHandle<App>,
    gbm: gbm::Device<Card>,
    dmabuf: ZwpLinuxDmabufV1,
    surface: wl_surface::WlSurface,
    sync: WpLinuxDrmSyncobjSurfaceV1,
    /// Point N: buffer N is finished.
    acquire: Timeline,
    /// Point N: the compositor does not need buffer N anymore.
    release: Timeline,
    size: (u32, u32),
    color: u32,
    hold: bool,
    buffers: Vec<gbm::BufferObject<()>>,
    exit: bool,
}

impl App {
    fn draw(&mut self) {
        let (w, h) = self.size;
        let flags = BufferObjectFlags::LINEAR | BufferObjectFlags::RENDERING;
        let mut bo = self.gbm.create_buffer_object::<()>(w, h, DrmFourcc::Xrgb8888, flags).expect("GPU buffer");
        let pixel = (self.color | 0xff00_0000).to_le_bytes();
        bo.map_mut(0, 0, w, h, |map| map.buffer_mut().as_chunks_mut::<4>().0.fill(pixel)).expect("map");

        let params = self.dmabuf.create_params(&self.qh, ());
        let modifier: u64 = bo.modifier().into();
        params.add(bo.fd().expect("dmabuf").as_fd(), 0, 0, bo.stride(), (modifier >> 32) as u32, modifier as u32);
        let no_flags = zwp_linux_buffer_params_v1::Flags::empty();
        let buffer = params.create_immed(w as i32, h as i32, DrmFourcc::Xrgb8888 as u32, no_flags, &self.qh, ());
        self.buffers.push(bo);
        let point = self.buffers.len() as u64;
        if !self.hold {
            self.finish_buffers();
        }
        self.sync.set_acquire_point(&self.acquire.proxy, (point >> 32) as u32, point as u32);
        self.sync.set_release_point(&self.release.proxy, (point >> 32) as u32, point as u32);
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage_buffer(0, 0, w as i32, h as i32);
        self.surface.commit();
        println!("drew {w}x{h}");
    }

    fn finish_buffers(&self) {
        let point = self.buffers.len() as u64;
        self.gbm.syncobj_timeline_signal(&[self.acquire.handle], &[point]).expect("signal");
    }

    fn command(&mut self, line: &str) {
        match line.split_once(' ').unwrap_or((line, "")) {
            ("color", color) => {
                self.color = u32::from_str_radix(color, 16).expect("RRGGBB");
                self.draw();
            }
            ("hold", _) => self.hold = true,
            ("go", _) => {
                self.hold = false;
                self.finish_buffers();
            }
            ("released", _) => {
                let mut points = [0];
                self.gbm.syncobj_timeline_query(&[self.release.handle], &mut points, false).expect("query");
                println!("released {} of {}", points[0], self.buffers.len());
            }
            _ => eprintln!("unknown command {line:?}"),
        }
        println!("did {line}");
    }
}

fn main() {
    let title = std::env::args().nth(1).unwrap_or_else(|| "gpu".into());
    let path = std::fs::read_dir("/dev/dri").expect("/dev/dri").flatten().map(|e| e.path());
    let path = path.filter(|p| p.to_string_lossy().contains("renderD")).min().expect("a render node");
    let file = std::fs::OpenOptions::new().read(true).write(true).open(path).expect("render node");
    let gbm = gbm::Device::new(Card(file.into())).expect("GBM");

    let conn = Connection::connect_to_env().expect("no Wayland compositor");
    let (globals, queue) = registry_queue_init::<App>(&conn).expect("registry");
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=6, ()).expect("wl_compositor");
    let wm: XdgWmBase = globals.bind(&qh, 1..=6, ()).expect("xdg_wm_base");
    let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 3..=3, ()).expect("linux-dmabuf");
    let syncobj: WpLinuxDrmSyncobjManagerV1 = globals.bind(&qh, 1..=1, ()).expect("explicit sync");

    let timeline = || {
        let handle = gbm.create_syncobj(false).expect("syncobj");
        let fd = gbm.syncobj_to_fd(handle, false).expect("syncobj fd");
        Timeline { handle, proxy: syncobj.import_timeline(fd.as_fd(), &qh, ()) }
    };
    let (acquire, release) = (timeline(), timeline());
    let surface = compositor.create_surface(&qh, ());
    let sync = syncobj.get_surface(&surface, &qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(title.clone());
    toplevel.set_app_id(title);
    surface.commit();

    let mut event_loop: EventLoop<App> = EventLoop::try_new().expect("event loop");
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle()).expect("wayland source");
    let (tx, commands) = channel::channel();
    let delay = std::env::var("GPU_CLIENT_COMMAND_DELAY_MS").ok().and_then(|ms| ms.parse().ok());
    let delay = std::time::Duration::from_millis(delay.unwrap_or(0));
    std::thread::spawn(move || {
        std::io::stdin().lock().lines().map_while(Result::ok).try_for_each(|line| {
            std::thread::sleep(delay);
            tx.send(line)
        })
    });
    let on_command = |event: calloop::channel::Event<String>, _: &mut (), app: &mut App| {
        if let channel::Event::Msg(line) = event {
            app.command(&line);
        }
    };
    event_loop.handle().insert_source(commands, on_command).expect("commands");

    let (size, color) = ((300, 200), 0xcc_0000);
    let mut app = App { qh, gbm, dmabuf, surface, sync, acquire, release, size, color, hold: false, buffers: Vec::new(), exit: false };
    // Fails when the compositor exits.
    while !app.exit && event_loop.dispatch(None, &mut app).is_ok() {}
    toplevel.destroy();
    xdg_surface.destroy();
    app.sync.destroy();
    app.surface.destroy();
    let _ = conn.flush();
}

impl Dispatch<XdgSurface, ()> for App {
    fn event(app: &mut App, xdg: &XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            app.draw();
        }
    }
}

impl Dispatch<XdgToplevel, ()> for App {
    fn event(app: &mut App, _: &XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => {
                app.size = (width as u32, height as u32);
            }
            xdg_toplevel::Event::Close => app.exit = true,
            _ => {}
        }
    }
}

impl Dispatch<XdgWmBase, ()> for App {
    fn event(_: &mut App, wm: &XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut App,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for App {
    fn event(_: &mut App, _: &ZwpLinuxDmabufV1, _: zwp_linux_dmabuf_v1::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {}
}

delegate_noop!(App: ignore wl_compositor::WlCompositor);
delegate_noop!(App: ignore wl_surface::WlSurface);
delegate_noop!(App: ignore wl_buffer::WlBuffer);
delegate_noop!(App: ignore ZwpLinuxBufferParamsV1);
delegate_noop!(App: WpLinuxDrmSyncobjManagerV1);
delegate_noop!(App: WpLinuxDrmSyncobjSurfaceV1);
delegate_noop!(App: WpLinuxDrmSyncobjTimelineV1);
