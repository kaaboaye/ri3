//! PipeWire video streams: one source node per screen cast. ri3 drives each stream itself and fills shared
//! memory (memfd) buffers from its renderer whenever what the cast shows changes, so consumers in other
//! processes (Chromium, Firefox, OBS, GStreamer) map them without copies.

use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::spa;
use rustix::fs::{MemfdFlags, SealFlags};
use rustix::mm::{MapFlags, ProtFlags};
use spa::param::ParamType;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::serialize::PodSerializer;
use spa::pod::{ChoiceValue, Object, Pod, Property, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};

/// Frame rate offered to consumers when they do not ask for less.
pub const MAX_FPS: u32 = 60;

/// Our side of a stream starts a moment before the consumer's, and a frame sent in between is lost. With nothing
/// changing on screen there would be no other, so the first picture is sent again this long after a start.
const REPEAT_AFTER_START: [Duration; 3] =
    [Duration::from_millis(50), Duration::from_millis(250), Duration::from_millis(1000)];

/// Byte layouts a stream can carry, as named by PipeWire (`BGRx` is B, G, R, x in memory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgrx,
    Bgra,
    Rgbx,
    Rgba,
}

impl PixelFormat {
    /// In order of preference.
    const ALL: [PixelFormat; 4] = [PixelFormat::Bgrx, PixelFormat::Bgra, PixelFormat::Rgbx, PixelFormat::Rgba];

    fn spa(self) -> VideoFormat {
        match self {
            PixelFormat::Bgrx => VideoFormat::BGRx,
            PixelFormat::Bgra => VideoFormat::BGRA,
            PixelFormat::Rgbx => VideoFormat::RGBx,
            PixelFormat::Rgba => VideoFormat::RGBA,
        }
    }

    fn from_spa(format: VideoFormat) -> Option<PixelFormat> {
        PixelFormat::ALL.into_iter().find(|f| f.spa() == format)
    }

    /// Whether blue comes first in memory (DRM's `ARGB8888`/`XRGB8888` on little-endian).
    pub fn blue_first(self) -> bool {
        matches!(self, PixelFormat::Bgrx | PixelFormat::Bgra)
    }
}

/// What a consumer agreed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Negotiated {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    /// Frames per second the consumer takes at most.
    pub max_fps: u32,
}

impl Negotiated {
    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Connecting,
    Paused,
    Streaming,
    /// Disconnected or failed; the cast ends.
    Gone(String),
}

/// Stream state the PipeWire callbacks update and the compositor reads.
pub struct Shared {
    pub state: State,
    pub node_id: Option<u32>,
    pub format: Option<Negotiated>,
    /// The next frame must be sent even without damage: a consumer started, or buffers were replaced.
    pub needs_frame: bool,
    /// When to send the picture again although nothing changed, soonest first (see [`REPEAT_AFTER_START`]).
    pub repeats: Vec<Instant>,
    buffers: Vec<MappedBuffer>,
}

/// A memfd buffer ri3 allocated for a stream.
struct MappedBuffer {
    raw: *mut pw::sys::pw_buffer,
    _fd: OwnedFd,
    ptr: *mut std::ffi::c_void,
    size: usize,
    /// The picture it holds (see [`Frame::holds`]).
    holds: Option<u64>,
}

impl Drop for MappedBuffer {
    fn drop(&mut self) {
        // Safety: `ptr` is a mapping of `size` bytes made in `add_buffer` and used by nothing else by now.
        unsafe {
            let _ = rustix::mm::munmap(self.ptr, self.size);
        }
    }
}

/// The connection to the PipeWire daemon, driven from ri3's event loop.
/// Fields drop in order: the listener before the core, the core before its context and loop.
pub struct PipeWire {
    _listener: pw::core::Listener,
    core: pw::core::CoreRc,
    _context: pw::context::ContextRc,
    main_loop: pw::main_loop::MainLoopRc,
    /// The daemon went away or refused us.
    pub failed: Rc<Cell<bool>>,
}

impl PipeWire {
    pub fn connect() -> Result<PipeWire, String> {
        pw::init();
        let main_loop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("PipeWire loop: {e}"))?;
        let context = pw::context::ContextRc::new(&main_loop, None).map_err(|e| format!("PipeWire context: {e}"))?;
        let core = context.connect_rc(None).map_err(|e| format!("cannot connect to PipeWire: {e}"))?;
        let failed = Rc::new(Cell::new(false));
        let listener = core
            .add_listener_local()
            .error({
                let failed = failed.clone();
                move |id, _seq, res, message| {
                    tracing::warn!(id, res, message, "PipeWire error");
                    if id == pw::core::PW_ID_CORE {
                        failed.set(true);
                    }
                }
            })
            .register();
        Ok(PipeWire { _listener: listener, core, _context: context, main_loop, failed })
    }

    /// Readable when [`PipeWire::dispatch`] has work. A duplicate, so the event loop can let go of it after the
    /// connection is gone.
    pub fn fd(&self) -> std::io::Result<OwnedFd> {
        self.main_loop.loop_().fd().try_clone_to_owned()
    }

    /// Runs PipeWire's pending work (stream events, messages from the daemon) without blocking.
    pub fn dispatch(&self) {
        self.main_loop.loop_().iterate(pw::loop_::Timeout::Finite(Duration::ZERO));
    }

    /// Creates a video source node of `width`×`height` pixels.
    pub fn create_stream(&self, name: &str, description: &str, width: u32, height: u32) -> Result<CastStream, String> {
        let mut props = pw::properties::PropertiesBox::new();
        props.insert(*pw::keys::MEDIA_CLASS, "Video/Source");
        props.insert(*pw::keys::MEDIA_TYPE, "Video");
        props.insert(*pw::keys::MEDIA_CATEGORY, "Capture");
        props.insert(*pw::keys::MEDIA_ROLE, "Screen");
        props.insert(*pw::keys::NODE_NAME, name);
        props.insert(*pw::keys::NODE_DESCRIPTION, description);
        let stream = pw::stream::StreamRc::new(self.core.clone(), name, props).map_err(|e| format!("PipeWire stream: {e}"))?;

        let shared = Rc::new(RefCell::new(Shared {
            state: State::Connecting,
            node_id: None,
            format: None,
            needs_frame: true,
            repeats: Vec::new(),
            buffers: Vec::new(),
        }));
        let listener = stream
            .add_local_listener::<()>()
            .state_changed({
                let shared = shared.clone();
                move |stream, _, _old, new| {
                    let mut shared = shared.borrow_mut();
                    let id = stream.node_id();
                    if id != pw::constants::ID_ANY {
                        shared.node_id = Some(id);
                    }
                    shared.state = match new {
                        pw::stream::StreamState::Streaming => {
                            shared.needs_frame = true;
                            shared.repeats = REPEAT_AFTER_START.iter().map(|&after| Instant::now() + after).collect();
                            State::Streaming
                        }
                        pw::stream::StreamState::Paused => State::Paused,
                        pw::stream::StreamState::Connecting => State::Connecting,
                        pw::stream::StreamState::Unconnected => State::Gone("disconnected".into()),
                        pw::stream::StreamState::Error(e) => State::Gone(e),
                    };
                    tracing::debug!(node = id, state = ?shared.state, "screen cast stream");
                }
            })
            .param_changed({
                let shared = shared.clone();
                move |stream, _, id, param| param_changed(stream, &shared, id, param)
            })
            .add_buffer({
                let shared = shared.clone();
                move |_, _, buffer| add_buffer(&shared, buffer)
            })
            .remove_buffer({
                let shared = shared.clone();
                move |_, _, buffer| shared.borrow_mut().buffers.retain(|b| b.raw != buffer)
            })
            .register()
            .map_err(|e| format!("PipeWire stream listener: {e}"))?;

        let format = enum_format(width, height);
        let mut params = [Pod::from_bytes(&format).ok_or("bad format pod")?];
        stream
            .connect(
                spa::utils::Direction::Output,
                None,
                pw::stream::StreamFlags::DRIVER | pw::stream::StreamFlags::ALLOC_BUFFERS,
                &mut params,
            )
            .map_err(|e| format!("PipeWire stream connect: {e}"))?;
        Ok(CastStream { stream, listener: Some(listener), shared, offered: (width, height) })
    }
}

pub struct CastStream {
    stream: pw::stream::StreamRc,
    listener: Option<pw::stream::StreamListener<()>>,
    pub shared: Rc<RefCell<Shared>>,
    /// The size last offered to consumers.
    offered: (u32, u32),
}

/// A dequeued buffer to draw the next frame into.
pub struct Frame {
    raw: *mut pw::sys::pw_buffer,
    pub format: Negotiated,
    /// The number of the picture this buffer was last filled with: only what changed since needs copying.
    pub holds: Option<u64>,
}

impl Frame {
    /// The pixels: `height` rows of `stride` bytes.
    pub fn pixels(&mut self) -> &mut [u8] {
        // Safety: a dequeued buffer has the memfd mapping set up in `add_buffer`, `maxsize` bytes long, and
        // belongs to us until it is queued.
        unsafe {
            let data = &mut *(*(*self.raw).buffer).datas;
            let len = (self.format.stride() * self.format.height as usize).min(data.maxsize as usize);
            std::slice::from_raw_parts_mut(data.data as *mut u8, len)
        }
    }
}

impl CastStream {
    /// A consumer is receiving frames: only then is there anything to draw.
    pub fn is_streaming(&self) -> bool {
        self.shared.borrow().state == State::Streaming
    }

    pub fn node_id(&self) -> Option<u32> {
        self.shared.borrow().node_id
    }

    pub fn state(&self) -> State {
        self.shared.borrow().state.clone()
    }

    /// Asks consumers to switch to a new size; until they did, frames keep the old one.
    pub fn offer_size(&mut self, width: u32, height: u32) {
        if self.offered == (width, height) {
            return;
        }
        self.offered = (width, height);
        let format = enum_format(width, height);
        let Some(pod) = Pod::from_bytes(&format) else { return };
        if let Err(err) = self.stream.update_params(&mut [pod]) {
            tracing::warn!(?err, "screen cast: cannot offer a new size");
        }
    }

    /// A free buffer, while a consumer is streaming.
    pub fn dequeue(&self) -> Option<Frame> {
        let format = {
            let shared = self.shared.borrow();
            if shared.state != State::Streaming {
                return None;
            }
            shared.format?
        };
        // Safety: buffers come from this stream and go back through `queue`.
        let raw = unsafe { self.stream.dequeue_raw_buffer() };
        if raw.is_null() {
            return None;
        }
        // Safety: `raw` is a valid buffer of this stream.
        let ours = unsafe {
            let spa_buffer = (*raw).buffer;
            !spa_buffer.is_null() && (*spa_buffer).n_datas > 0 && !(*(*spa_buffer).datas).data.is_null()
        };
        if !ours {
            // Safety: hands the buffer back untouched.
            unsafe { self.stream.queue_raw_buffer(raw) };
            return None;
        }
        let holds = self.shared.borrow().buffers.iter().find(|b| b.raw == raw).and_then(|b| b.holds);
        Some(Frame { raw, format, holds })
    }

    /// Returns a buffer that could not be filled. It is marked corrupted, so consumers skip it.
    pub fn give_back(&self, frame: Frame) {
        if let Some(buffer) = self.shared.borrow_mut().buffers.iter_mut().find(|b| b.raw == frame.raw) {
            buffer.holds = None;
        }
        // Safety: `frame` holds a buffer dequeued from this stream.
        unsafe {
            let chunk = &mut *(*(*(*frame.raw).buffer).datas).chunk;
            chunk.size = 0;
            chunk.flags = spa::sys::SPA_CHUNK_FLAG_CORRUPTED as i32;
            self.stream.queue_raw_buffer(frame.raw);
        }
    }

    /// Sends a frame filled with picture number `picture`. `seq` numbers frames, `pts` is the monotonic time in
    /// nanoseconds.
    pub fn queue(&self, frame: Frame, picture: u64, seq: u64, pts: i64) {
        if let Some(buffer) = self.shared.borrow_mut().buffers.iter_mut().find(|b| b.raw == frame.raw) {
            buffer.holds = Some(picture);
        }
        // Safety: `frame` holds a buffer dequeued from this stream; its spa_buffer, data and metas are valid.
        unsafe {
            let spa_buffer = (*frame.raw).buffer;
            let data = &mut *(*spa_buffer).datas;
            let chunk = &mut *data.chunk;
            chunk.offset = 0;
            chunk.stride = frame.format.stride() as i32;
            chunk.size = (frame.format.stride() * frame.format.height as usize) as u32;
            chunk.flags = 0;
            for i in 0..(*spa_buffer).n_metas as usize {
                let meta = &*(*spa_buffer).metas.add(i);
                if meta.type_ == spa::sys::SPA_META_Header
                    && meta.size as usize >= std::mem::size_of::<spa::sys::spa_meta_header>()
                {
                    let header = &mut *(meta.data as *mut spa::sys::spa_meta_header);
                    header.flags = 0;
                    header.offset = 0;
                    header.pts = pts;
                    header.dts_offset = 0;
                    header.seq = seq;
                }
            }
            self.stream.queue_raw_buffer(frame.raw);
        }
        if self.stream.is_driving()
            && let Err(err) = self.stream.trigger_process()
        {
            tracing::debug!(?err, "screen cast: trigger_process");
        }
    }
}

impl Drop for CastStream {
    fn drop(&mut self) {
        // Disconnecting first lets `remove_buffer` unmap our buffers while the listener still runs.
        let _ = self.stream.disconnect();
        self.listener.take();
        self.shared.borrow_mut().buffers.clear();
    }
}

fn serialize(object: Object) -> Vec<u8> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object)).expect("pod serializes").0.into_inner()
}

/// Raw video of exactly `width`×`height`, in any of our pixel formats, at a variable frame rate up to
/// [`MAX_FPS`].
fn enum_format(width: u32, height: u32) -> Vec<u8> {
    let formats: Vec<Id> = PixelFormat::ALL.iter().map(|f| Id(f.spa().as_raw())).collect();
    serialize(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: vec![
            Property::new(FormatProperties::MediaType.as_raw(), Value::Id(Id(MediaType::Video.as_raw()))),
            Property::new(FormatProperties::MediaSubtype.as_raw(), Value::Id(Id(MediaSubtype::Raw.as_raw()))),
            Property::new(
                FormatProperties::VideoFormat.as_raw(),
                Value::Choice(ChoiceValue::Id(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Enum { default: formats[0], alternatives: formats },
                ))),
            ),
            Property::new(FormatProperties::VideoSize.as_raw(), Value::Rectangle(Rectangle { width, height })),
            Property::new(FormatProperties::VideoFramerate.as_raw(), Value::Fraction(Fraction { num: 0, denom: 1 })),
            Property::new(
                FormatProperties::VideoMaxFramerate.as_raw(),
                Value::Choice(ChoiceValue::Fraction(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: Fraction { num: MAX_FPS, denom: 1 },
                        min: Fraction { num: 1, denom: 1 },
                        max: Fraction { num: MAX_FPS, denom: 1 },
                    },
                ))),
            ),
        ],
    })
}

/// One memfd block per buffer of `stride`×`height` bytes, plus a header for timestamps.
fn buffer_params(format: &Negotiated) -> [Vec<u8>; 2] {
    let stride = format.stride() as i32;
    let size = stride * format.height as i32;
    let buffers = serialize(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(
                spa::sys::SPA_PARAM_BUFFERS_buffers,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range { default: 4, min: 2, max: 16 },
                ))),
            ),
            Property::new(spa::sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
            Property::new(spa::sys::SPA_PARAM_BUFFERS_size, Value::Int(size)),
            Property::new(spa::sys::SPA_PARAM_BUFFERS_stride, Value::Int(stride)),
            Property::new(
                spa::sys::SPA_PARAM_BUFFERS_dataType,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Flags { default: 1 << spa::sys::SPA_DATA_MemFd, flags: vec![] },
                ))),
            ),
        ],
    });
    let meta = serialize(Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(spa::sys::SPA_PARAM_META_type, Value::Id(Id(spa::sys::SPA_META_Header))),
            Property::new(
                spa::sys::SPA_PARAM_META_size,
                Value::Int(std::mem::size_of::<spa::sys::spa_meta_header>() as i32),
            ),
        ],
    });
    [buffers, meta]
}

fn param_changed(stream: &pw::stream::Stream, shared: &Rc<RefCell<Shared>>, id: u32, param: Option<&Pod>) {
    if id != ParamType::Format.as_raw() {
        return;
    }
    let Some(param) = param else {
        shared.borrow_mut().format = None;
        return;
    };
    let mut info = VideoInfoRaw::new();
    if let Err(err) = info.parse(param) {
        tracing::warn!(?err, "screen cast: unreadable format");
        return;
    }
    let Some(format) = PixelFormat::from_spa(info.format()) else {
        tracing::warn!(format = ?info.format(), "screen cast: consumer chose an unknown format");
        return;
    };
    let max = info.max_framerate();
    let max_fps = if max.num > 0 && max.denom > 0 { (max.num / max.denom).clamp(1, MAX_FPS) } else { MAX_FPS };
    let negotiated = Negotiated { format, width: info.size().width, height: info.size().height, max_fps };
    tracing::info!(?negotiated, "screen cast format");
    {
        let mut shared = shared.borrow_mut();
        shared.format = Some(negotiated);
        shared.needs_frame = true;
    }
    let params = buffer_params(&negotiated);
    let mut pods: Vec<&Pod> = params.iter().filter_map(|p| Pod::from_bytes(p)).collect();
    if let Err(err) = stream.update_params(&mut pods) {
        tracing::warn!(?err, "screen cast: cannot set buffer parameters");
    }
}

/// Gives a new buffer its memory: a sealed memfd, mapped here.
fn add_buffer(shared: &Rc<RefCell<Shared>>, buffer: *mut pw::sys::pw_buffer) {
    let mut shared = shared.borrow_mut();
    let Some(format) = shared.format else { return };
    let size = format.stride() * format.height as usize;
    // Safety: PipeWire hands us a valid buffer with at least the one data block we asked for.
    let data = unsafe {
        let spa_buffer = (*buffer).buffer;
        if spa_buffer.is_null() || (*spa_buffer).n_datas < 1 {
            return;
        }
        &mut *(*spa_buffer).datas
    };
    // When a buffer is added, `type` holds the types the consumer accepts.
    if data.type_ & (1 << spa::sys::SPA_DATA_MemFd) == 0 {
        tracing::warn!(types = data.type_, "screen cast: consumer does not take memfd buffers");
        return;
    }
    let allocate = || -> rustix::io::Result<(OwnedFd, *mut std::ffi::c_void)> {
        let fd = rustix::fs::memfd_create("ri3-screencast", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
        rustix::fs::ftruncate(&fd, size as u64)?;
        rustix::fs::fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::SEAL)?;
        // Safety: a fresh shared mapping of a file we own.
        let ptr = unsafe {
            rustix::mm::mmap(std::ptr::null_mut(), size, ProtFlags::READ | ProtFlags::WRITE, MapFlags::SHARED, &fd, 0)?
        };
        Ok((fd, ptr))
    };
    let (fd, ptr) = match allocate() {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(?err, "screen cast: cannot allocate a buffer");
            return;
        }
    };
    data.type_ = spa::sys::SPA_DATA_MemFd;
    data.flags = spa::sys::SPA_DATA_FLAG_READWRITE;
    data.fd = fd.as_raw_fd() as i64;
    data.mapoffset = 0;
    data.maxsize = size as u32;
    data.data = ptr;
    shared.buffers.push(MappedBuffer { raw: buffer, _fd: fd, ptr, size, holds: None });
    shared.needs_frame = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_format_is_a_fixed_size_video_format() {
        let bytes = enum_format(1234, 567);
        let pod = Pod::from_bytes(&bytes).unwrap();
        let (_, value) = spa::pod::deserialize::PodDeserializer::deserialize_any_from(pod.as_bytes()).unwrap();
        let Value::Object(object) = value else { panic!("not an object") };
        assert_eq!(object.id, ParamType::EnumFormat.as_raw());
        let size = object.properties.iter().find(|p| p.key == FormatProperties::VideoSize.as_raw()).unwrap();
        assert_eq!(size.value, Value::Rectangle(Rectangle { width: 1234, height: 567 }));
        let format = object.properties.iter().find(|p| p.key == FormatProperties::VideoFormat.as_raw()).unwrap();
        let Value::Choice(ChoiceValue::Id(Choice(_, ChoiceEnum::Enum { default, .. }))) = &format.value else {
            panic!("format is not a choice")
        };
        assert_eq!(*default, Id(VideoFormat::BGRx.as_raw()), "BGRx first");
    }

    #[test]
    fn buffers_are_one_memfd_block_per_frame() {
        let format = Negotiated { format: PixelFormat::Bgrx, width: 100, height: 50, max_fps: 30 };
        let [buffers, meta] = buffer_params(&format);
        let (_, Value::Object(object)) =
            spa::pod::deserialize::PodDeserializer::deserialize_any_from(&buffers).unwrap()
        else {
            panic!()
        };
        let get = |key| object.properties.iter().find(|p| p.key == key).unwrap().value.clone();
        assert_eq!(get(spa::sys::SPA_PARAM_BUFFERS_size), Value::Int(100 * 4 * 50));
        assert_eq!(get(spa::sys::SPA_PARAM_BUFFERS_stride), Value::Int(400));
        assert!(Pod::from_bytes(&meta).is_some());
    }
}
