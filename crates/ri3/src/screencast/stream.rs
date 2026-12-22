//! PipeWire video streams: one source node per screen cast. ri3 drives each stream itself and sends a frame
//! whenever what the cast shows changes.
//!
//! Frames travel in one of two kinds of buffers, as the consumer (Chromium, Firefox, OBS, GStreamer) can:
//! - on the GPU (dmabuf): ri3 draws straight into the buffer the consumer samples from, nothing is copied. Both
//!   have to agree on a memory layout (DRM modifier) first: ri3 offers those it can draw to, the consumer
//!   answers with those it can read, and ri3 allocates a buffer to see which one the driver picks.
//! - in shared memory (memfd), which the consumer maps: the changed part of the picture is copied there.

use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::spa;
use rustix::fs::{MemfdFlags, SealFlags};
use rustix::mm::{MapFlags, ProtFlags};
use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf};
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Allocator, Buffer, Fourcc, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use spa::param::ParamType;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::serialize::PodSerializer;
use spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};

/// Frame rate offered to consumers when they do not ask for less.
pub const MAX_FPS: u32 = 60;

/// Our side of a stream starts a moment before the consumer's, and a frame sent in between is lost. With nothing
/// changing on screen there would be no other, so the first picture is sent again this long after a start.
const REPEAT_AFTER_START: [Duration; 3] =
    [Duration::from_millis(50), Duration::from_millis(250), Duration::from_millis(1000)];

/// For tests: when a consumer pauses the stream, ri3 sends one more frame (marked corrupted) and waits until
/// PipeWire's data thread has taken it, as happens to a frame whose GPU work finished just as the consumer paused
/// for a new size (`tests/e2e/screencast.sh`). The node is out of the graph by then, so the frame stays in its io
/// (see [`forget_unsent_frame`]).
const FRAME_ON_PAUSE_ENV: &str = "RI3_CAST_FRAME_ON_PAUSE";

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

    fn fourcc(self) -> Fourcc {
        match self {
            PixelFormat::Bgrx => Fourcc::Xrgb8888,
            PixelFormat::Bgra => Fourcc::Argb8888,
            PixelFormat::Rgbx => Fourcc::Xbgr8888,
            PixelFormat::Rgba => Fourcc::Abgr8888,
        }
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
    /// The memory layout of GPU buffers; `None` for shared memory.
    pub modifier: Option<Modifier>,
}

/// Where GPU buffers for casts come from.
pub struct GpuMemory {
    allocator: RefCell<GbmAllocator<DrmDeviceFd>>,
    /// What the renderer can draw to.
    formats: FormatSet,
}

impl GpuMemory {
    pub fn new(gbm: GbmDevice<DrmDeviceFd>, formats: FormatSet) -> GpuMemory {
        GpuMemory { allocator: RefCell::new(GbmAllocator::new(gbm, GbmBufferFlags::RENDERING)), formats }
    }

    fn modifiers(&self, format: PixelFormat) -> Vec<Modifier> {
        let fourcc = format.fourcc();
        let modifiers: Vec<Modifier> = self.formats.iter().filter(|f| f.code == fourcc).map(|f| f.modifier).collect();
        // Without an explicit layout the two sides could disagree; only for drivers that have nothing else.
        let explicit: Vec<Modifier> = modifiers.iter().copied().filter(|m| *m != Modifier::Invalid).collect();
        if explicit.is_empty() { modifiers } else { explicit }
    }

    /// A buffer in one of `modifiers`, the one the driver likes best.
    fn allocate(&self, format: PixelFormat, width: u32, height: u32, modifiers: &[Modifier]) -> Result<Dmabuf, String> {
        let buffer = self.allocator.borrow_mut().create_buffer(width, height, format.fourcc(), modifiers);
        buffer.map_err(|err| err.to_string())?.export().map_err(|err| err.to_string())
    }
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
    buffers: Vec<StreamBuffer>,
    /// Numbers the buffers, see [`StreamBuffer::serial`].
    added: u64,
    /// The stream's io as last attached (see [`forget_unsent_frame`]), for [`FRAME_ON_PAUSE_ENV`].
    io: *mut spa::sys::spa_io_buffers,
}

/// A buffer ri3 allocated for a stream.
struct StreamBuffer {
    raw: *mut pw::sys::pw_buffer,
    /// Tells it from the buffers before it: PipeWire keeps its buffers in an array, so the buffers that replace
    /// those of an earlier size have the same addresses (`raw`).
    serial: u64,
    memory: Memory,
    /// The picture it holds (see [`Frame::holds`]).
    holds: Option<u64>,
}

enum Memory {
    Mapped(#[expect(dead_code, reason = "unmaps the memory when dropped")] Mapping),
    Gpu(Dmabuf),
}

/// A memfd and where it is mapped here.
struct Mapping {
    fd: OwnedFd,
    ptr: *mut std::ffi::c_void,
    size: usize,
}

impl Mapping {
    fn new(size: usize) -> rustix::io::Result<Mapping> {
        let fd = rustix::fs::memfd_create("ri3-screencast", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
        rustix::fs::ftruncate(&fd, size as u64)?;
        rustix::fs::fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::SEAL)?;
        // Safety: a fresh shared mapping of a file we own.
        let ptr = unsafe {
            rustix::mm::mmap(std::ptr::null_mut(), size, ProtFlags::READ | ProtFlags::WRITE, MapFlags::SHARED, &fd, 0)?
        };
        Ok(Mapping { fd, ptr, size })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // Safety: `ptr` is a mapping of `size` bytes made in `new` and used by nothing else by now.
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

    /// Creates a video source node of `width`×`height` pixels, with GPU buffers if there is memory for them.
    pub fn create_stream(
        &self,
        name: &str,
        description: &str,
        (width, height): (u32, u32),
        gpu: Option<Rc<GpuMemory>>,
    ) -> Result<CastStream, String> {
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
            added: 0,
            io: std::ptr::null_mut(),
        }));
        let frame_on_pause = std::env::var_os(FRAME_ON_PAUSE_ENV).is_some();
        let listener = stream
            .add_local_listener::<()>()
            .state_changed({
                let shared = shared.clone();
                move |stream, _, old, new| {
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
                    let paused = shared.state == State::Paused && matches!(old, pw::stream::StreamState::Streaming);
                    if frame_on_pause && paused {
                        // Safety: the stream's own callback, with its io as last attached.
                        unsafe { send_on_pause(stream, shared.io) };
                    }
                }
            })
            .param_changed({
                let (shared, gpu) = (shared.clone(), gpu.clone());
                move |stream, _, id, param| param_changed(stream, &shared, gpu.as_deref(), id, param)
            })
            .add_buffer({
                let (shared, gpu) = (shared.clone(), gpu.clone());
                move |_, _, buffer| {
                    if let Err(err) = add_buffer(&shared, gpu.as_deref(), buffer) {
                        tracing::warn!(err, "screen cast: no buffer");
                    }
                }
            })
            .remove_buffer({
                let shared = shared.clone();
                move |_, _, buffer| shared.borrow_mut().buffers.retain(|b| b.raw != buffer)
            })
            .io_changed({
                let shared = shared.clone();
                move |_, _, id, area, size| {
                    if id != spa::sys::SPA_IO_Buffers {
                        return;
                    }
                    let mut io = area as *mut spa::sys::spa_io_buffers;
                    if (size as usize) < std::mem::size_of::<spa::sys::spa_io_buffers>() {
                        io = std::ptr::null_mut();
                    }
                    // Safety: PipeWire attaches the io for the new buffers; the node is not in the graph yet.
                    unsafe { forget_unsent_frame(io) };
                    shared.borrow_mut().io = io;
                }
            })
            .register()
            .map_err(|e| format!("PipeWire stream listener: {e}"))?;

        let formats = enum_formats(width, height, gpu.as_deref(), None);
        let mut params = pods(&formats);
        stream
            .connect(
                spa::utils::Direction::Output,
                None,
                pw::stream::StreamFlags::DRIVER | pw::stream::StreamFlags::ALLOC_BUFFERS,
                &mut params,
            )
            .map_err(|e| format!("PipeWire stream connect: {e}"))?;
        Ok(CastStream { stream, listener: Some(listener), shared, gpu, offered: (width, height) })
    }
}

pub struct CastStream {
    stream: pw::stream::StreamRc,
    listener: Option<pw::stream::StreamListener<()>>,
    pub shared: Rc<RefCell<Shared>>,
    gpu: Option<Rc<GpuMemory>>,
    /// The size last offered to consumers.
    offered: (u32, u32),
}

/// A dequeued buffer to draw the next frame into.
pub struct Frame {
    raw: *mut pw::sys::pw_buffer,
    serial: u64,
    pub format: Negotiated,
    /// The number of the picture this buffer was last filled with: only what changed since needs drawing.
    pub holds: Option<u64>,
    /// The buffer to draw into, if it is on the GPU; else fill [`Frame::pixels`].
    pub dmabuf: Option<Dmabuf>,
}

impl Frame {
    /// The pixels of a buffer in shared memory: `height` rows of `stride` bytes.
    pub fn pixels(&mut self) -> &mut [u8] {
        if self.dmabuf.is_some() {
            return &mut [];
        }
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
        let formats = enum_formats(width, height, self.gpu.as_deref(), None);
        if let Err(err) = self.stream.update_params(&mut pods(&formats)) {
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
        let shared = self.shared.borrow();
        let Some(buffer) = shared.buffers.iter().find(|b| b.raw == raw) else {
            // One without memory (see `add_buffer`): consumers are told that it holds no frame.
            // Safety: a buffer just dequeued from this stream.
            unsafe { self.send_empty(raw) };
            return None;
        };
        let dmabuf = match &buffer.memory {
            Memory::Gpu(dmabuf) => Some(dmabuf.clone()),
            Memory::Mapped(_) => None,
        };
        Some(Frame { raw, serial: buffer.serial, format, holds: buffer.holds, dmabuf })
    }

    /// Returns a buffer that could not be filled. It is marked corrupted, so consumers skip it.
    pub fn give_back(&self, frame: Frame) {
        if self.set_holds(&frame, None) {
            // Safety: `frame` holds a buffer dequeued from this stream, which is still there.
            unsafe { self.send_empty(frame.raw) };
        }
    }

    /// Queues a dequeued buffer marked as holding no frame: corrupted and empty, which consumers skip.
    ///
    /// # Safety
    /// `raw` is a buffer dequeued from this stream and not queued since.
    unsafe fn send_empty(&self, raw: *mut pw::sys::pw_buffer) {
        unsafe {
            mark_empty(raw);
            self.stream.queue_raw_buffer(raw);
        }
    }

    /// Notes which picture a dequeued buffer holds. `false` if the buffer is gone: the stream was set up anew
    /// since it was dequeued (a buffer at the same address is another one, which is not ours to fill or send).
    fn set_holds(&self, frame: &Frame, picture: Option<u64>) -> bool {
        let mut shared = self.shared.borrow_mut();
        let buffer = shared.buffers.iter_mut().find(|b| b.raw == frame.raw && b.serial == frame.serial);
        let found = buffer.map(|b| b.holds = picture).is_some();
        if !found {
            tracing::debug!(size = ?(frame.format.width, frame.format.height), "screen cast: a frame for replaced buffers is dropped");
        }
        found
    }

    /// Sends a frame filled with picture number `picture`. `seq` numbers frames, `pts` is the monotonic time in
    /// nanoseconds.
    pub fn queue(&self, frame: Frame, picture: u64, seq: u64, pts: i64) {
        if !self.set_holds(&frame, Some(picture)) {
            return;
        }
        // Safety: `frame` holds a buffer dequeued from this stream; its spa_buffer, datas and metas are valid.
        unsafe {
            let spa_buffer = (*frame.raw).buffer;
            let stride = frame.format.stride() as u32;
            let planes: Vec<(u32, u32)> = match &frame.dmabuf {
                Some(dmabuf) => dmabuf.offsets().zip(dmabuf.strides()).collect(),
                None => vec![(0, stride)],
            };
            for (i, (offset, stride)) in planes.into_iter().enumerate().take((*spa_buffer).n_datas as usize) {
                let chunk = &mut *(*(*spa_buffer).datas.add(i)).chunk;
                chunk.offset = offset;
                chunk.stride = stride as i32;
                // Consumers of GPU buffers only look at whether there is anything.
                chunk.size = stride * frame.format.height;
                chunk.flags = 0;
            }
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
        // The io goes with the stream's port, maybe without a word: nothing looks at it from here on.
        self.shared.borrow_mut().io = std::ptr::null_mut();
        // Disconnecting first lets `remove_buffer` unmap our buffers while the listener still runs.
        let _ = self.stream.disconnect();
        self.listener.take();
        self.shared.borrow_mut().buffers.clear();
    }
}

fn serialize(object: Object) -> Vec<u8> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object)).expect("pod serializes").0.into_inner()
}

fn pods(params: &[Vec<u8>]) -> Vec<&Pod> {
    params.iter().filter_map(|p| Pod::from_bytes(p)).collect()
}

/// The formats a stream offers, best first: GPU buffers (those of `agreed` in exactly that layout), then shared
/// memory.
fn enum_formats(width: u32, height: u32, gpu: Option<&GpuMemory>, agreed: Option<(PixelFormat, Modifier)>) -> Vec<Vec<u8>> {
    let mut formats = Vec::new();
    if let Some((format, modifier)) = agreed {
        formats.push(enum_format(width, height, &[format], &[modifier]));
    }
    for format in gpu.iter().flat_map(|_| PixelFormat::ALL) {
        let modifiers = gpu.map(|gpu| gpu.modifiers(format)).unwrap_or_default();
        if !modifiers.is_empty() {
            formats.push(enum_format(width, height, &[format], &modifiers));
        }
    }
    formats.push(enum_format(width, height, &PixelFormat::ALL, &[]));
    formats
}

/// Raw video of exactly `width`×`height` at a variable frame rate up to [`MAX_FPS`], in one of `formats` and, on
/// the GPU, one of `modifiers`. One modifier is final; of several the consumer picks those it can read and
/// leaves the choice to us.
fn enum_format(width: u32, height: u32, formats: &[PixelFormat], modifiers: &[Modifier]) -> Vec<u8> {
    let formats: Vec<Id> = formats.iter().map(|f| Id(f.spa().as_raw())).collect();
    let mut properties = vec![
        Property::new(FormatProperties::MediaType.as_raw(), Value::Id(Id(MediaType::Video.as_raw()))),
        Property::new(FormatProperties::MediaSubtype.as_raw(), Value::Id(Id(MediaSubtype::Raw.as_raw()))),
        Property::new(
            FormatProperties::VideoFormat.as_raw(),
            Value::Choice(ChoiceValue::Id(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum { default: formats[0], alternatives: formats },
            ))),
        ),
    ];
    let modifiers: Vec<i64> = modifiers.iter().map(|m| u64::from(*m) as i64).collect();
    match modifiers[..] {
        [] => {}
        [modifier] => properties.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY,
            value: Value::Long(modifier),
        }),
        [default, ..] => properties.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
            value: Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum { default, alternatives: modifiers },
            ))),
        }),
    }
    properties.extend([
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
    ]);
    serialize(Object { type_: SpaTypes::ObjectParamFormat.as_raw(), id: ParamType::EnumFormat.as_raw(), properties })
}

/// The modifiers in a format the consumer answered with, and whether the choice among them is ours.
fn answered_modifiers(format: &Pod) -> Option<(Vec<Modifier>, bool)> {
    let (_, value) = spa::pod::deserialize::PodDeserializer::deserialize_any_from(format.as_bytes()).ok()?;
    let Value::Object(object) = value else { return None };
    let property = object.properties.into_iter().find(|p| p.key == FormatProperties::VideoModifier.as_raw())?;
    let modifiers = match property.value {
        Value::Long(modifier) => vec![modifier],
        Value::Choice(ChoiceValue::Long(Choice(_, choice))) => match choice {
            ChoiceEnum::Enum { alternatives, default } if alternatives.is_empty() => vec![default],
            ChoiceEnum::Enum { alternatives, .. } => alternatives,
            ChoiceEnum::None(modifier) => vec![modifier],
            _ => return None,
        },
        _ => return None,
    };
    let modifiers = modifiers.into_iter().map(|m| Modifier::from(m as u64)).collect();
    Some((modifiers, property.flags.contains(PropertyFlags::DONT_FIXATE)))
}

/// The buffers for `format` (`planes` data blocks each on the GPU, else one memfd), plus a header for
/// timestamps.
fn buffer_params(format: &Negotiated, planes: usize) -> [Vec<u8>; 2] {
    let stride = format.stride() as i32;
    let size = stride * format.height as i32;
    let (data_type, blocks) = match format.modifier {
        Some(_) => (spa::sys::SPA_DATA_DmaBuf, planes as i32),
        None => (spa::sys::SPA_DATA_MemFd, 1),
    };
    let mut properties = vec![
        Property::new(
            spa::sys::SPA_PARAM_BUFFERS_buffers,
            Value::Choice(ChoiceValue::Int(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range { default: 4, min: 2, max: 16 },
            ))),
        ),
        Property::new(spa::sys::SPA_PARAM_BUFFERS_blocks, Value::Int(blocks)),
        Property::new(
            spa::sys::SPA_PARAM_BUFFERS_dataType,
            Value::Choice(ChoiceValue::Int(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Flags { default: 1 << data_type, flags: vec![] },
            ))),
        ),
    ];
    if format.modifier.is_none() {
        properties.push(Property::new(spa::sys::SPA_PARAM_BUFFERS_size, Value::Int(size)));
        properties.push(Property::new(spa::sys::SPA_PARAM_BUFFERS_stride, Value::Int(stride)));
    }
    let buffers = serialize(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties,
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

fn param_changed(
    stream: &pw::stream::Stream,
    shared: &Rc<RefCell<Shared>>,
    gpu: Option<&GpuMemory>,
    id: u32,
    param: Option<&Pod>,
) {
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
    let (width, height) = (info.size().width, info.size().height);
    let update = |params: &[Vec<u8>]| {
        if let Err(err) = stream.update_params(&mut pods(params)) {
            tracing::warn!(?err, "screen cast: cannot update the stream's parameters");
        }
    };

    let (mut modifier, mut planes) = (None, 1);
    if let (Some(gpu), Some((modifiers, choose))) = (gpu, answered_modifiers(param)) {
        // A trial allocation tells which layout the driver picks and how many planes it has.
        match gpu.allocate(format, width, height, &modifiers) {
            Ok(dmabuf) if choose => {
                let agreed = (format, dmabuf.format().modifier);
                return update(&enum_formats(width, height, Some(gpu), Some(agreed)));
            }
            Ok(dmabuf) => (modifier, planes) = (Some(dmabuf.format().modifier), dmabuf.num_planes()),
            Err(err) => {
                tracing::warn!(err, ?format, "screen cast: no GPU buffers, using shared memory");
                return update(&enum_formats(width, height, None, None));
            }
        }
    }

    let max = info.max_framerate();
    let max_fps = if max.num > 0 && max.denom > 0 { (max.num / max.denom).clamp(1, MAX_FPS) } else { MAX_FPS };
    let negotiated = Negotiated { format, width, height, max_fps, modifier };
    tracing::info!(?negotiated, "screen cast format");
    {
        let mut shared = shared.borrow_mut();
        shared.format = Some(negotiated);
        shared.needs_frame = true;
    }
    update(&buffer_params(&negotiated, planes));
}

/// Marks a dequeued buffer as holding no frame: corrupted and empty, which consumers skip.
///
/// # Safety
/// `raw` is a buffer dequeued from a stream and not queued since.
unsafe fn mark_empty(raw: *mut pw::sys::pw_buffer) {
    // Safety: a dequeued buffer's spa_buffer has `n_datas` data blocks, each with its chunk.
    unsafe {
        let spa_buffer = (*raw).buffer;
        for i in 0..(*spa_buffer).n_datas as usize {
            let chunk = &mut *(*(*spa_buffer).datas.add(i)).chunk;
            chunk.size = 0;
            chunk.flags = spa::sys::SPA_CHUNK_FLAG_CORRUPTED as i32;
        }
    }
}

/// See [`FRAME_ON_PAUSE_ENV`].
///
/// # Safety
/// Called from `stream`'s own callback; `io` is null or the io attached to it.
unsafe fn send_on_pause(stream: &pw::stream::Stream, io: *mut spa::sys::spa_io_buffers) {
    // Safety: a buffer dequeued here goes straight back.
    unsafe {
        let raw = stream.dequeue_raw_buffer();
        if raw.is_null() {
            return;
        }
        mark_empty(raw);
        stream.queue_raw_buffer(raw);
    }
    if stream.trigger_process().is_err() || io.is_null() {
        return;
    }
    let start = Instant::now();
    // Safety: `io` is attached (PipeWire says when it detaches it, and a stream that is dropped forgets it first); the
    // data thread writes its status.
    while unsafe { std::ptr::read_volatile(&raw const (*io).status) } != spa::sys::SPA_STATUS_HAVE_DATA as i32
        && start.elapsed() < Duration::from_millis(100)
    {
        std::thread::sleep(Duration::from_millis(1));
    }
    tracing::debug!(taken = ?start.elapsed(), "screen cast: a frame sent as the stream paused (for tests)");
}

/// PipeWire keeps a stream's io (where the node takes the next queued frame from) from one set of buffers to the next,
/// and attaches it again only once the new buffers are there. A frame the node took into it while it was out of the
/// graph never went out and stays there: that happens to a frame queued just as the consumer paused the stream for a
/// new format, and the stream's own reset of a waiting frame when its buffers are cleared misses it, as
/// `pw_impl_port_set_param` detaches the io first. The first cycle with the new buffers would send its number, which
/// now names a new buffer ri3 never filled: all its blocks empty and not marked corrupted (offset, stride, size and
/// flags 0). And as a cycle takes no frame while one waits there, each frame after it would go out only with the next:
/// a window that stopped changing stayed in the stream as it was before.
///
/// # Safety
/// `io` is null or the io PipeWire attaches to the stream, with no cycle running on it.
unsafe fn forget_unsent_frame(io: *mut spa::sys::spa_io_buffers) {
    // Safety: see above.
    let Some(io) = (unsafe { io.as_mut() }) else { return };
    if io.status == spa::sys::SPA_STATUS_HAVE_DATA as i32 {
        tracing::info!(buffer = io.buffer_id, "screen cast: a frame for replaced buffers was still waiting to go out");
        io.buffer_id = spa::sys::SPA_ID_INVALID;
        io.status = spa::sys::SPA_STATUS_OK as i32;
    }
}

/// Gives a new buffer its memory: a dmabuf, or a sealed memfd, mapped here.
fn add_buffer(shared: &Rc<RefCell<Shared>>, gpu: Option<&GpuMemory>, buffer: *mut pw::sys::pw_buffer) -> Result<(), String> {
    let mut shared = shared.borrow_mut();
    let format = shared.format.ok_or("no format yet")?;
    // Safety: PipeWire hands us a valid buffer with `n_datas` data blocks.
    let datas = unsafe {
        let spa_buffer = (*buffer).buffer;
        if spa_buffer.is_null() || (*spa_buffer).n_datas < 1 {
            return Err("a buffer without data blocks".into());
        }
        std::slice::from_raw_parts_mut((*spa_buffer).datas, (*spa_buffer).n_datas as usize)
    };
    // When a buffer is added, `type` holds the types the consumer accepts.
    let accepted = datas[0].type_;
    let accepts = |data_type: u32| accepted & (1 << data_type) != 0;
    let memory = match (format.modifier, gpu) {
        (Some(modifier), Some(gpu)) if accepts(spa::sys::SPA_DATA_DmaBuf) => {
            let dmabuf = gpu.allocate(format.format, format.width, format.height, &[modifier])?;
            if dmabuf.num_planes() != datas.len() {
                return Err(format!("{} planes for {} data blocks", dmabuf.num_planes(), datas.len()));
            }
            for (data, (fd, stride)) in datas.iter_mut().zip(dmabuf.handles().zip(dmabuf.strides())) {
                data.type_ = spa::sys::SPA_DATA_DmaBuf;
                data.flags = spa::sys::SPA_DATA_FLAG_READWRITE;
                data.fd = fd.as_raw_fd() as i64;
                data.mapoffset = 0;
                data.maxsize = stride * format.height;
                data.data = std::ptr::null_mut();
            }
            Memory::Gpu(dmabuf)
        }
        (None, _) if accepts(spa::sys::SPA_DATA_MemFd) => {
            let mapping = Mapping::new(format.stride() * format.height as usize).map_err(|err| err.to_string())?;
            let data = &mut datas[0];
            data.type_ = spa::sys::SPA_DATA_MemFd;
            data.flags = spa::sys::SPA_DATA_FLAG_READWRITE;
            data.fd = mapping.fd.as_raw_fd() as i64;
            data.mapoffset = 0;
            data.maxsize = mapping.size as u32;
            data.data = mapping.ptr;
            Memory::Mapped(mapping)
        }
        _ => return Err(format!("the consumer takes other kinds of buffers ({accepted:#x})")),
    };
    shared.added += 1;
    let serial = shared.added;
    shared.buffers.push(StreamBuffer { raw: buffer, serial, memory, holds: None });
    shared.needs_frame = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_format_is_a_fixed_size_video_format() {
        let bytes = enum_format(1234, 567, &PixelFormat::ALL, &[]);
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
        let format = Negotiated { format: PixelFormat::Bgrx, width: 100, height: 50, max_fps: 30, modifier: None };
        let [buffers, meta] = buffer_params(&format, 1);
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

    #[test]
    fn the_choice_of_a_memory_layout_is_negotiated() {
        let (linear, tiled) = (Modifier::Linear, Modifier::from(0x0200_0000_0000_0001));
        let offer = enum_format(10, 10, &[PixelFormat::Bgrx], &[linear, tiled]);
        assert_eq!(answered_modifiers(Pod::from_bytes(&offer).unwrap()), Some((vec![linear, tiled], true)), "ours to choose");
        let agreed = enum_format(10, 10, &[PixelFormat::Bgrx], &[tiled]);
        assert_eq!(answered_modifiers(Pod::from_bytes(&agreed).unwrap()), Some((vec![tiled], false)), "settled");
        let memory = enum_format(10, 10, &PixelFormat::ALL, &[]);
        assert_eq!(answered_modifiers(Pod::from_bytes(&memory).unwrap()), None, "shared memory has no layouts");
    }
}
