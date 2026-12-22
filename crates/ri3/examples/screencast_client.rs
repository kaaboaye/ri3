//! A screen-cast consumer for end-to-end tests, using the same path as Chromium and Firefox: the *frontend*
//! portal (`org.freedesktop.portal.ScreenCast` on `org.freedesktop.portal.Desktop`), then PipeWire through the
//! portal's remote.
//!
//!     screencast_client [--dmabuf] [--types N] [--cursor-mode N] [--persist-mode N] [--restore-token T] [--out DIR]
//!
//! Prints `started node=ID size=WxH restore_token=T` once the portal answered, then reads commands on stdin:
//! `snap NAME` saves the latest frame (the first one, if none came yet) to `DIR/screencast-NAME.png` and prints
//! `snap NAME WxH frames=N top=RRGGBB:FRACTION second=…`, where `frames` counts all frames received so far;
//! with `--dmabuf` it takes frames in GPU buffers, like Chromium, and reads them back with the GPU;
//! `quit` closes the session. Exits with 1 if the portal refused. A frame it cannot read ends it with
//! `error MESSAGE` (what the frame's buffer said) and exit status 2. With `SCREENCAST_CLIENT_TRACE` set it describes
//! every buffer it takes on stderr.

#[path = "common/portal.rs"]
mod portal;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::BufRead;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::panic::AssertUnwindSafe;
use std::rc::Rc;

use pipewire as pw;
use pw::spa;
use smithay::backend::allocator::dmabuf::{Dmabuf, DmabufFlags};
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::allocator::{Buffer, Fourcc, Modifier};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{ExportMem, ImportDma, Renderer};
use smithay::utils::{DeviceFd, Rectangle as GpuRectangle};
use spa::buffer::ChunkFlags;
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

use portal::{DEST, PATH, Vardict, request};

const IFACE: &str = "org.freedesktop.portal.ScreenCast";

fn variant<'a>(v: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(v.into()).unwrap()
}

struct Options {
    dmabuf: bool,
    types: u32,
    cursor_mode: u32,
    persist_mode: u32,
    restore_token: Option<String>,
    out: String,
}

fn parse_args() -> Options {
    let mut o = Options { dmabuf: false, types: 3, cursor_mode: 1, persist_mode: 0, restore_token: None, out: "target/e2e".into() };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().expect("missing value");
        match a.as_str() {
            "--dmabuf" => o.dmabuf = true,
            "--types" => o.types = value().parse().unwrap(),
            "--cursor-mode" => o.cursor_mode = value().parse().unwrap(),
            "--persist-mode" => o.persist_mode = value().parse().unwrap(),
            "--restore-token" => o.restore_token = Some(value()),
            "--out" => o.out = value(),
            _ => panic!("unknown argument {a}"),
        }
    }
    o
}

async fn start_portal(o: &Options) -> zbus::Result<(Connection, OwnedObjectPath, u32, OwnedFd, String)> {
    let conn = Connection::session().await?;
    let (code, results) = request(
        &conn,
        IFACE,
        "CreateSession",
        "create",
        (HashMap::from([("handle_token", variant("create")), ("session_handle_token", variant("session"))]),),
    )
    .await?;
    if code != 0 {
        return Err(zbus::Error::Failure(format!("CreateSession answered {code}")));
    }
    let session: String = results.get("session_handle").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).expect("session_handle");
    let session = OwnedObjectPath::try_from(session).unwrap();

    let mut select = HashMap::from([
        ("handle_token", variant("select")),
        ("types", variant(o.types)),
        ("multiple", variant(false)),
        ("cursor_mode", variant(o.cursor_mode)),
    ]);
    if o.persist_mode != 0 {
        select.insert("persist_mode", variant(o.persist_mode));
    }
    if let Some(token) = &o.restore_token {
        select.insert("restore_token", variant(token.as_str()));
    }
    let (code, _) = request(&conn, IFACE, "SelectSources", "select", (&session, select)).await?;
    if code != 0 {
        return Err(zbus::Error::Failure(format!("SelectSources answered {code}")));
    }

    let (code, results) =
        request(&conn, IFACE, "Start", "start", (&session, "", HashMap::from([("handle_token", variant("start"))]))).await?;
    if code != 0 {
        return Err(zbus::Error::Failure(format!("Start answered {code}")));
    }
    let streams: Vec<(u32, Vardict)> = results.get("streams").expect("streams").try_clone()?.try_into()?;
    let (node, props) = streams.into_iter().next().expect("one stream");
    let size: (i32, i32) = props.get("size").and_then(|v| v.try_clone().ok()?.try_into().ok()).unwrap_or_default();
    let token = results.get("restore_token").and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap_or_default();
    println!("started node={node} size={}x{} restore_token={token}", size.0, size.1);

    let fd: zbus::OwnedFd = conn
        .call_method(Some(DEST), PATH, Some(IFACE), "OpenPipeWireRemote", &(&session, Vardict::new()))
        .await?
        .body()
        .deserialize()?;
    Ok((conn, session, node, fd.into(), token))
}

/// Opens the GPU to read frames in GPU buffers.
fn open_gpu() -> GlesRenderer {
    let file = std::fs::OpenOptions::new().read(true).write(true).open("/dev/dri/renderD128").expect("a render node");
    let gbm = GbmDevice::new(DeviceFd::from(OwnedFd::from(file))).expect("GBM");
    let display = unsafe { EGLDisplay::new(gbm) }.expect("EGL display");
    unsafe { GlesRenderer::new(EGLContext::new(&display).expect("EGL context")) }.expect("GLES renderer")
}

/// Reads a frame back as tightly packed RGBA.
fn read_dmabuf(gpu: &mut GlesRenderer, dmabuf: &Dmabuf) -> Result<Vec<u8>, String> {
    let texture = gpu.import_dmabuf(dmabuf, None).map_err(|err| format!("import the frame: {err:?}"))?;
    let mapping = gpu
        .copy_texture(&texture, GpuRectangle::from_size(dmabuf.size()), Fourcc::Abgr8888)
        .map_err(|err| format!("copy the frame: {err:?}"))?;
    Ok(gpu.map_texture(&mapping).map_err(|err| format!("map the frame: {err:?}"))?.to_vec())
}

/// The frame's buffer, as described by its PipeWire data blocks.
fn dmabuf_of(datas: &[spa::buffer::Data], (format, width, height): (VideoFormat, u32, u32), modifier: u64) -> Result<Dmabuf, String> {
    let fourcc = match format {
        VideoFormat::BGRx => Fourcc::Xrgb8888,
        VideoFormat::BGRA => Fourcc::Argb8888,
        VideoFormat::RGBx => Fourcc::Xbgr8888,
        _ => Fourcc::Abgr8888,
    };
    let mut builder = Dmabuf::builder((width as i32, height as i32), fourcc, Modifier::from(modifier), DmabufFlags::empty());
    for data in datas {
        // Safety: the stream keeps the descriptor open while the buffer exists.
        let fd = unsafe { BorrowedFd::borrow_raw(data.as_raw().fd as i32) }.try_clone_to_owned();
        let fd = fd.map_err(|err| format!("the buffer's descriptor {}: {err}", data.as_raw().fd))?;
        builder.add_plane(fd, data.chunk().offset(), data.chunk().stride() as u32);
    }
    builder.build().ok_or_else(|| "a buffer without planes".to_string())
}

/// What a buffer's data blocks say, for error messages.
fn describe(datas: &[spa::buffer::Data]) -> String {
    let blocks: Vec<String> = datas
        .iter()
        .map(|data| {
            let (raw, chunk) = (data.as_raw(), data.chunk());
            format!(
                "{:?} fd {} maxsize {}: offset {} stride {} size {} flags {:#x}",
                data.type_(),
                raw.fd,
                raw.maxsize,
                chunk.offset(),
                chunk.stride(),
                chunk.size(),
                chunk.flags().bits()
            )
        })
        .collect();
    format!("[{}]", blocks.join(", "))
}

/// The latest frame (tightly packed, in `format`), and snapshots asked for before the first one came.
#[derive(Default)]
struct Frames {
    gpu: Option<GlesRenderer>,
    format: Option<(VideoFormat, u32, u32)>,
    modifier: u64,
    count: u64,
    latest: Option<(VideoFormat, u32, u32, Vec<u8>)>,
    pending: Vec<String>,
    out: String,
}

/// Takes the next frame, if one came.
fn take_frame(stream: &pw::stream::Stream, frames: &RefCell<Frames>) -> Result<(), String> {
    let Some(mut buffer) = stream.dequeue_buffer() else { return Ok(()) };
    let datas = buffer.datas_mut();
    if std::env::var_os("SCREENCAST_CLIENT_TRACE").is_some() {
        eprintln!("consumer: buffer {}", describe(datas));
    }
    let Some(first) = datas.first() else { return Ok(()) };
    // Like Chromium and OBS: a buffer the producer marked as broken holds no frame (ri3 sends those when it could
    // not draw one). One left empty without saying so is an error: ri3 never sends it.
    if first.chunk().flags().contains(ChunkFlags::CORRUPTED) {
        eprintln!("consumer: skipped a buffer marked corrupted {}", describe(datas));
        return Ok(());
    }
    if first.chunk().size() == 0 {
        return Err(format!("an empty buffer not marked corrupted, data {}", describe(datas)));
    }
    if first.type_() == spa::buffer::DataType::DmaBuf {
        let mut frames = frames.borrow_mut();
        let (Some(format), modifier) = (frames.format, frames.modifier) else { return Ok(()) };
        let Some(gpu) = &mut frames.gpu else { return Ok(()) };
        let pixels = dmabuf_of(datas, format, modifier).and_then(|dmabuf| read_dmabuf(gpu, &dmabuf));
        let pixels = pixels.map_err(|err| {
            format!("{err} ({:?} {}x{} modifier {modifier:#x}, data {})", format.0, format.1, format.2, describe(datas))
        })?;
        // What the frame needed on the GPU goes now, not when the renderer would free it on its own (never here).
        let _ = gpu.cleanup_texture_cache();
        frames.count += 1;
        frames.latest = Some((VideoFormat::RGBA, format.1, format.2, pixels));
        for name in std::mem::take(&mut frames.pending) {
            save(&frames, &name);
        }
        return Ok(());
    }
    let Some(data) = datas.first_mut() else { return Ok(()) };
    let (offset, stride) = (data.chunk().offset() as usize, data.chunk().stride().max(0) as usize);
    let mut frames = frames.borrow_mut();
    let Some((format, width, height)) = frames.format else { return Ok(()) };
    let Some(bytes) = data.data() else { return Ok(()) };
    if stride < width as usize * 4 || offset + stride * (height as usize).saturating_sub(1) + width as usize * 4 > bytes.len() {
        return Err(format!("a buffer too small for {width}x{height}, data {}", describe(datas)));
    }
    frames.count += 1;
    let row = width as usize * 4;
    let mut pixels = frames.latest.take().map(|(.., p)| p).unwrap_or_default();
    pixels.clear();
    for y in 0..height as usize {
        pixels.extend_from_slice(&bytes[offset + y * stride..][..row]);
    }
    frames.latest = Some((format, width, height, pixels));
    for name in std::mem::take(&mut frames.pending) {
        save(&frames, &name);
    }
    Ok(())
}

/// Runs a callback of the PipeWire loop. A panic cannot unwind out of one (the process would abort without saying
/// why), and a frame that cannot be read is an error too: either ends the loop, after `error MESSAGE` on stdout.
fn guarded(failed: &Cell<bool>, mainloop: &pw::main_loop::MainLoopRc, f: impl FnOnce() -> Result<(), String>) {
    let error = match std::panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => return,
        Ok(Err(err)) => err,
        Err(panic) => {
            let message = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied());
            format!("panic: {}", message.unwrap_or("?"))
        }
    };
    println!("error {error}");
    eprintln!("consumer: error {error}");
    failed.set(true);
    mainloop.quit();
}

fn save(frames: &Frames, name: &str) {
    let Some((format, width, height, pixels)) = &frames.latest else { return };
    let (width, height) = (*width, *height);
    let blue_first = matches!(*format, VideoFormat::BGRx | VideoFormat::BGRA);
    let rgba: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| if blue_first { [p[2], p[1], p[0], 255] } else { [p[0], p[1], p[2], 255] })
        .collect();
    let path = format!("{}/screencast-{name}.png", frames.out);
    let file = std::fs::File::create(&path).expect("create PNG");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().unwrap().write_image_data(&rgba).unwrap();
    // The two most common colors and their share of the picture.
    let mut counts: HashMap<[u8; 3], usize> = HashMap::new();
    for p in rgba.as_chunks::<4>().0 {
        *counts.entry([p[0], p[1], p[2]]).or_default() += 1;
    }
    let mut top: Vec<_> = counts.into_iter().collect();
    top.sort_by_key(|color| std::cmp::Reverse(color.1));
    let total = (width * height).max(1) as f64;
    let colors: Vec<String> = top
        .iter()
        .take(2)
        .map(|(c, n)| format!("{:02x}{:02x}{:02x}:{:.2}", c[0], c[1], c[2], *n as f64 / total))
        .collect();
    println!("snap {name} {width}x{height} frames={} top={}", frames.count, colors.join(" second="));
}

/// Raw video of any size, in GPU buffers if `modifiers` are given.
fn enum_format(modifiers: &[i64]) -> Vec<u8> {
    let formats: Vec<Id> =
        [VideoFormat::BGRx, VideoFormat::BGRA, VideoFormat::RGBx, VideoFormat::RGBA].iter().map(|f| Id(f.as_raw())).collect();
    let mut object = Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: vec![
            Property::new(spa::param::format::FormatProperties::MediaType.as_raw(), Value::Id(Id(spa::param::format::MediaType::Video.as_raw()))),
            Property::new(spa::param::format::FormatProperties::MediaSubtype.as_raw(), Value::Id(Id(spa::param::format::MediaSubtype::Raw.as_raw()))),
            Property::new(
                spa::param::format::FormatProperties::VideoFormat.as_raw(),
                Value::Choice(ChoiceValue::Id(Choice(ChoiceFlags::empty(), ChoiceEnum::Enum { default: formats[0], alternatives: formats }))),
            ),
            Property::new(
                spa::param::format::FormatProperties::VideoSize.as_raw(),
                Value::Choice(ChoiceValue::Rectangle(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: Rectangle { width: 640, height: 480 },
                        min: Rectangle { width: 1, height: 1 },
                        max: Rectangle { width: 8192, height: 8192 },
                    },
                ))),
            ),
            Property::new(
                spa::param::format::FormatProperties::VideoFramerate.as_raw(),
                Value::Choice(ChoiceValue::Fraction(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: Fraction { num: 30, denom: 1 },
                        min: Fraction { num: 0, denom: 1 },
                        max: Fraction { num: 1000, denom: 1 },
                    },
                ))),
            ),
        ],
    };
    if let Some(&default) = modifiers.first() {
        let choice = Choice(ChoiceFlags::empty(), ChoiceEnum::Enum { default, alternatives: modifiers.to_vec() });
        object.properties.push(Property {
            key: spa::param::format::FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
            value: Value::Choice(ChoiceValue::Long(choice)),
        });
    }
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object)).unwrap().0.into_inner()
}

fn main() {
    let options = parse_args();
    let (conn, session, node, fd, _token) = match zbus::block_on(start_portal(&options)) {
        Ok(v) => v,
        Err(err) => {
            println!("failed {err}");
            std::process::exit(1);
        }
    };

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).unwrap();
    let context = pw::context::ContextRc::new(&mainloop, None).unwrap();
    let core = context.connect_fd_rc(fd, None).expect("PipeWire remote from the portal");
    let mut props = pw::properties::PropertiesBox::new();
    props.insert(*pw::keys::MEDIA_TYPE, "Video");
    props.insert(*pw::keys::MEDIA_CATEGORY, "Capture");
    props.insert(*pw::keys::MEDIA_ROLE, "Screen");
    let stream = pw::stream::StreamRc::new(core, "ri3-e2e-consumer", props).unwrap();
    let gpu = options.dmabuf.then(open_gpu);
    let modifiers: Vec<i64> = gpu
        .iter()
        .flat_map(|gpu| gpu.dmabuf_formats().iter().filter(|f| f.code == Fourcc::Xrgb8888).map(|f| f.modifier).collect::<Vec<_>>())
        .map(|modifier| u64::from(modifier) as i64)
        .collect();
    let frames = Rc::new(RefCell::new(Frames { gpu, out: options.out, ..Default::default() }));
    let failed = Rc::new(Cell::new(false));

    let _listener = stream
        .add_local_listener::<()>()
        .state_changed(|_, _, old, new| eprintln!("consumer: {old:?} -> {new:?}"))
        .param_changed({
            let frames = frames.clone();
            move |_, _, id, param| {
                let Some(param) = param else { return };
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                let mut info = VideoInfoRaw::new();
                if info.parse(param).is_ok() {
                    let (format, size, modifier) = (info.format(), info.size(), info.modifier());
                    eprintln!("consumer: format {format:?} {}x{} modifier {modifier:#x}", size.width, size.height);
                    let mut frames = frames.borrow_mut();
                    frames.format = Some((format, size.width, size.height));
                    frames.modifier = modifier;
                }
            }
        })
        .process({
            let (frames, failed, mainloop) = (frames.clone(), failed.clone(), mainloop.clone());
            move |stream, _| guarded(&failed, &mainloop, || take_frame(stream, &frames))
        })
        .register()
        .unwrap();

    let format = enum_format(&modifiers);
    let mut params = [Pod::from_bytes(&format).unwrap()];
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .unwrap();

    // Commands from stdin reach the loop through a PipeWire channel.
    let (tx, rx) = pw::channel::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
        let _ = tx.send("quit".into());
    });
    let _commands = rx.attach(mainloop.loop_(), {
        let (mainloop, failed) = (mainloop.clone(), failed.clone());
        move |line| {
            guarded(&failed, &mainloop, || {
                let mut words = line.split_whitespace();
                match (words.next(), words.next()) {
                    (Some("snap"), Some(name)) => {
                        let mut frames = frames.borrow_mut();
                        if frames.latest.is_some() {
                            save(&frames, name);
                        } else {
                            frames.pending.push(name.to_string());
                        }
                    }
                    (Some("quit"), _) => mainloop.quit(),
                    _ => eprintln!("consumer: unknown command {line:?}"),
                }
                Ok(())
            })
        }
    });
    mainloop.run();

    let _ = zbus::block_on(conn.call_method(Some(DEST), session.as_str(), Some("org.freedesktop.portal.Session"), "Close", &()));
    println!("closed");
    if failed.get() {
        std::process::exit(2);
    }
}
