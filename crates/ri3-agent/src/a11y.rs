//! AT-SPI accessibility tree inspection and actions for agent sessions.
//!
//! Connects exclusively to the agent session's own isolated D-Bus / AT-SPI bus (never the user's desktop bus) and
//! verifies via `org.freedesktop.DBus.GetConnectionUnixProcessID` that every AT-SPI application belongs to the
//! session's window set or supervisor process tree.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zbus::proxy::CacheProperties;
use zbus::{Connection, OwnedObjectPath, Proxy};

use crate::actions::type_text_exact;
use crate::session::{Failure, Reply, to_session};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Overall deadline and per-call D-Bus timeouts so a huge tree or stalled app cannot block `ri3-agent`.
const ACTION_DEADLINE: Duration = Duration::from_secs(8);
const VERIFY_DEADLINE: Duration = Duration::from_secs(3);
const CALL_TIMEOUT: Duration = Duration::from_millis(1500);
const VERIFY_CALL_TIMEOUT: Duration = Duration::from_millis(1000);
const DEFAULT_MAX_ELEMENTS: usize = 100;
const MAX_ELEMENTS_LIMIT: usize = 500;
const DEFAULT_MAX_DEPTH: usize = 20;
const MAX_DEPTH_LIMIT: usize = 64;
const DEFAULT_MAX_TEXT: usize = 120;
const MAX_TEXT_LIMIT: usize = 1000;
/// Hard caps on visited D-Bus nodes, children per node, and serialized element payload size.
const MAX_VISITED: usize = 2000;
const MAX_CHILDREN_PER_NODE: usize = 256;
const MAX_RESPONSE_BYTES: usize = 128 * 1024;
/// Replies of AT-SPI apps larger than this are not taken apart (see [`small`]).
const MAX_REPLY: usize = 64 * 1024;

const ATSPI_PREFIX: &str = "/org/a11y/atspi/accessible/";
const ATSPI_NULL_PATH: &str = "/org/a11y/atspi/null";
const REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
const REGISTRY_ROOT: &str = "/org/a11y/atspi/accessible/root";

const IFACE_ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const IFACE_COMPONENT: &str = "org.a11y.atspi.Component";
const IFACE_ACTION: &str = "org.a11y.atspi.Action";
const IFACE_TEXT: &str = "org.a11y.atspi.Text";
const IFACE_EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
const IFACE_VALUE: &str = "org.a11y.atspi.Value";
const IFACE_DOCUMENT: &str = "org.a11y.atspi.Document";
const IFACE_SELECTION: &str = "org.a11y.atspi.Selection";
const IFACE_COLLECTION: &str = "org.a11y.atspi.Collection";
const IFACE_PROPERTIES: &str = "org.freedesktop.DBus.Properties";

// AtspiStateType bit positions (from <at-spi-2.0/atspi/atspi-constants.h>).
const STATE_ACTIVE: u32 = 1;
const STATE_BUSY: u32 = 3;
const STATE_CHECKED: u32 = 4;
const STATE_COLLAPSED: u32 = 5;
const STATE_DEFUNCT: u32 = 6;
const STATE_EDITABLE: u32 = 7;
const STATE_ENABLED: u32 = 8;
const STATE_EXPANDABLE: u32 = 9;
const STATE_EXPANDED: u32 = 10;
const STATE_FOCUSABLE: u32 = 11;
const STATE_FOCUSED: u32 = 12;
const STATE_MODAL: u32 = 16;
const STATE_MULTI_LINE: u32 = 17;
const STATE_PRESSED: u32 = 20;
const STATE_SELECTABLE: u32 = 22;
const STATE_SELECTED: u32 = 23;
const STATE_SENSITIVE: u32 = 24;
const STATE_SHOWING: u32 = 25;
const STATE_VISIBLE: u32 = 30;
const STATE_INDETERMINATE: u32 = 32;
const STATE_REQUIRED: u32 = 33;
const STATE_INVALID_ENTRY: u32 = 36;
const STATE_VISITED: u32 = 40;
const STATE_CHECKABLE: u32 = 41;
const STATE_HAS_POPUP: u32 = 42;
const STATE_READ_ONLY: u32 = 43;

/// Compact representation of the 64-bit AT-SPI state bitset returned by `Accessible.GetState()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StateSet([u32; 2]);

impl StateSet {
    pub fn from_vec(raw: &[u32]) -> StateSet {
        StateSet([raw.first().copied().unwrap_or(0), raw.get(1).copied().unwrap_or(0)])
    }

    pub fn has(self, bit: u32) -> bool {
        let word = (bit / 32) as usize;
        let shift = bit % 32;
        word < 2 && (self.0[word] & (1u32 << shift)) != 0
    }

    pub fn is_visible(self) -> bool {
        self.has(STATE_SHOWING) || self.has(STATE_VISIBLE)
    }

    pub fn is_defunct(self) -> bool {
        self.has(STATE_DEFUNCT)
    }

    pub fn is_focused(self) -> bool {
        self.has(STATE_FOCUSED)
    }

    pub fn is_editable(self) -> bool {
        self.has(STATE_EDITABLE) && !self.has(STATE_READ_ONLY)
    }

    /// Concise, human- and model-readable state names (omitting noisy layout defaults).
    pub fn names(self) -> Vec<&'static str> {
        const REPORTED: &[(u32, &str)] = &[
            (STATE_FOCUSED, "focused"),
            (STATE_FOCUSABLE, "focusable"),
            (STATE_ENABLED, "enabled"),
            (STATE_EDITABLE, "editable"),
            (STATE_READ_ONLY, "read_only"),
            (STATE_CHECKED, "checked"),
            (STATE_CHECKABLE, "checkable"),
            (STATE_INDETERMINATE, "indeterminate"),
            (STATE_PRESSED, "pressed"),
            (STATE_SELECTED, "selected"),
            (STATE_SELECTABLE, "selectable"),
            (STATE_EXPANDED, "expanded"),
            (STATE_COLLAPSED, "collapsed"),
            (STATE_EXPANDABLE, "expandable"),
            (STATE_REQUIRED, "required"),
            (STATE_INVALID_ENTRY, "invalid"),
            (STATE_BUSY, "busy"),
            (STATE_MODAL, "modal"),
            (STATE_HAS_POPUP, "has_popup"),
            (STATE_MULTI_LINE, "multi_line"),
            (STATE_VISITED, "visited"),
            (STATE_ACTIVE, "active"),
        ];
        let mut out: Vec<&'static str> = REPORTED.iter().filter(|(bit, _)| self.has(*bit)).map(|(_, name)| *name).collect();
        if !self.has(STATE_ENABLED) {
            out.push("disabled");
        }
        out
    }
}

/// Short, stable, stateless element identifier encoding `(bus_name, object_path)`.
///
/// Examples:
/// - `(":1.5", "/org/a11y/atspi/accessible/42")` -> `"1.5/42"`
/// - `(":1.5", "/custom/path")` -> `"1.5:/custom/path"`
pub fn encode_id(bus_name: &str, path: &str) -> String {
    let bus = match bus_name.strip_prefix(':') {
        Some(rest) => rest.to_string(),
        None => format!("={bus_name}"),
    };
    if let Some(suffix) = path.strip_prefix(ATSPI_PREFIX) {
        format!("{bus}/{suffix}")
    } else {
        format!("{bus}:{path}")
    }
}

/// Decodes an element ID produced by [`encode_id`] back to `(bus_name, object_path)`.
pub fn decode_id(id: &str) -> Option<(String, String)> {
    let id = id.trim();
    if id.is_empty() || id.len() > 512 {
        return None;
    }
    let (bus_part, path) = if let Some((b, p)) = id.split_once(":/") {
        (b, format!("/{p}"))
    } else if let Some((b, suffix)) = id.split_once('/') {
        if suffix.is_empty() {
            return None;
        }
        (b, format!("{ATSPI_PREFIX}{suffix}"))
    } else {
        return None;
    };
    if bus_part.is_empty() || !path.starts_with('/') || path == ATSPI_NULL_PATH {
        return None;
    }
    let bus_name = match bus_part.strip_prefix('=') {
        Some(well_known) if !well_known.is_empty() => well_known.to_string(),
        None => format!(":{bus_part}"),
        _ => return None,
    };
    // Basic validation for D-Bus bus names and paths.
    if bus_name.contains(char::is_whitespace) || path.contains(char::is_whitespace) {
        return None;
    }
    Some((bus_name, path))
}

#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub id: u64,
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub pid: Option<u32>,
    pub focused: bool,
    /// The window it is a dialog of (X11 `WM_TRANSIENT_FOR`, Wayland `xdg_toplevel.set_parent`), see [`is_dialog_of`].
    pub transient_for: Option<u64>,
    pub surface_origin: (f64, f64),
}

impl WindowInfo {
    fn from_value(v: &Value) -> Option<WindowInfo> {
        let id = v["id"].as_u64()?;
        let surface_origin = v["surface_origin"]
            .as_array()
            .and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?)))
            .or_else(|| v["rect"].as_array().and_then(|a| Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))))
            .unwrap_or((0.0, 0.0));
        Some(WindowInfo {
            id,
            app_id: v["app_id"].as_str().map(String::from),
            title: v["title"].as_str().map(String::from),
            pid: v["pid"].as_u64().map(|p| p as u32),
            focused: v["focused"] == true,
            transient_for: v["transient_for"].as_u64(),
            surface_origin,
        })
    }

    /// The windows of a `windows` reply.
    pub fn list(reply: &Value) -> Vec<WindowInfo> {
        reply["windows"].as_array().into_iter().flatten().filter_map(WindowInfo::from_value).collect()
    }

    fn summary(&self) -> Value {
        json!({ "id": self.id, "app_id": self.app_id, "title": self.title })
    }
}

/// How AT-SPI coordinates of a window's elements map to the screen: from its frame's origin, and inside a web page
/// from the page's, at the page's scale. Chromium gives a page's elements in device pixels, its own controls in logical
/// ones: in a session drawn at scale 2.6 (a large window on the user's screen), a button of the page was 2.6 times as
/// far from the page's corner and as large as it is.
#[derive(Debug, Clone, Copy, Default)]
struct Placement {
    frame_origin: (i32, i32),
    web: Option<WebScale>,
}

/// A page whose elements' coordinates are scaled: where its document is in them (`raw`) and on the screen (`at`, in
/// the frame's coordinates), and by how much.
#[derive(Debug, Clone, Copy)]
struct WebScale {
    raw: (i32, i32),
    at: (i32, i32),
    scale: f64,
}

impl WebScale {
    /// The scale of a document from its extents and those of what holds it (Chromium's web view, which has the page's
    /// size in logical pixels); none where they agree, or do not say the same in both directions.
    fn of(doc: (i32, i32, i32, i32), holder: (i32, i32, i32, i32)) -> Option<WebScale> {
        let (dx, dy, dw, dh) = doc;
        let (hx, hy, hw, hh) = holder;
        if dw <= 0 || dh <= 0 || hw <= 0 || hh <= 0 {
            return None;
        }
        let (sx, sy) = (f64::from(dw) / f64::from(hw), f64::from(dh) / f64::from(hh));
        let same = (sx - sy).abs() <= 0.03 * sx.max(sy) + 2.0 / f64::from(hw.min(hh));
        (same && (sx - 1.0).abs() > 0.02).then_some(WebScale { raw: (dx, dy), at: (hx, hy), scale: (sx + sy) / 2.0 })
    }

    fn map(self, (x, y, w, h): (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
        let along = |v: i32, raw: i32, at: i32| (f64::from(at) + (f64::from(v) - f64::from(raw)) / self.scale).round() as i32;
        let size = |v: i32| (f64::from(v) / self.scale).round() as i32;
        (along(x, self.raw.0, self.at.0), along(y, self.raw.1, self.at.1), size(w), size(h))
    }
}

/// What an AT-SPI action does with what it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    /// Looks (`wait_for_*`).
    Read,
    /// Acts on it (click, focus, text, selection, scrolling).
    Write,
}

/// Whether `window` is a dialog of the window `parent`: transient for it, also through other dialogs (a question of its
/// Save As), and of its process. Another window of the same process (Mousepad's second document, Ctrl+Shift+N) is not,
/// nor are its dialogs; a window that names no parent is a dialog of nothing. As ri3 checks input (`is_dialog_of`).
pub fn is_dialog_of(windows: &[WindowInfo], window: &WindowInfo, parent: u64) -> bool {
    let Some(pid) = windows.iter().find(|w| w.id == parent).and_then(|w| w.pid) else { return false };
    if window.pid != Some(pid) {
        return false;
    }
    let mut current = window.transient_for;
    for _ in 0..32 {
        match current {
            Some(id) if id == parent => return true,
            Some(id) => current = windows.iter().find(|w| w.id == id).and_then(|w| w.transient_for),
            None => return false,
        }
    }
    false
}

/// A batch pinned to a window (`target_window_id`, passed on as `pinned_window`): its AT-SPI actions go to the window
/// with the keyboard focus, which has to be that window, or with `allow_dialogs` a dialog of it ([`is_dialog_of`]).
/// What names another window, or acts on one without the focus, fails, so that nothing happens in a window the batch is
/// not for. AT-SPI knows nothing of the compositor's windows: a window's elements are those of the one frame of its
/// process that has its title, and only where no other window of the process has the same title ([`bind_frame`]);
/// anything less certain is refused with `ambiguous_window`.
#[derive(Debug, Clone, Copy)]
struct Pinned {
    window: u64,
    allow_dialogs: bool,
}

impl Pinned {
    fn from_params(params: &Value) -> Option<Pinned> {
        Some(Pinned { window: params["pinned_window"].as_u64()?, allow_dialogs: params["allow_dialogs"] == true })
    }

    fn refused(self) -> Failure {
        let dialogs = if self.allow_dialogs { " or a dialog of it" } else { "" };
        Failure::new(
            "focus_changed",
            format!(
                "the batch is pinned to window {}: its accessibility actions go only to that window{dialogs} while it \
                 has the keyboard focus, and the element or the focus is elsewhere; nothing was done",
                self.window
            ),
        )
    }
}

/// Focused element and its containing browser document(s), used to verify domain/field before typing secrets.
#[derive(Debug, Clone)]
pub struct FocusedDocument {
    pub element_id: String,
    /// AT-SPI ID of the outermost (top-level) containing document node, when inside a browser document.
    pub top_document_id: Option<String>,
    /// What holds that document in the tree (a browser's web view): a new page takes its place there.
    pub top_document_holder: Option<String>,
    pub editable: bool,
    pub password: bool,
    /// Document URLs from innermost containing document up to the top-level tab document.
    pub document_urls: Vec<String>,
    /// Compositor keyboard/text-input focus serial observed before walking AT-SPI.
    pub focus_serial: Option<u64>,
}

/// A window a secret was typed into, as ri3 keeps it (see `secret.rs`): pictures and the window's text stay hidden
/// until its page is gone ([`page_gone`]), the window closed, or the agent unlocked them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    pub serial: u64,
    pub window: u64,
    /// AT-SPI ids of the document and the field the secret went into; none outside a browser.
    pub doc: Option<String>,
    pub element: Option<String>,
    /// What held the document (see [`FocusedDocument::top_document_holder`]).
    pub holder: Option<String>,
    /// The process of the window, when the guard was made: the guard is for all its windows.
    pub pid: Option<u32>,
}

/// The guards in a reply to `status`.
pub fn guards(status: &Value) -> Vec<Guard> {
    guards_in(status, "secret_guards")
}

/// The guards ri3 lifted as their pages were gone, in a reply to `status`.
pub fn retired_guards(status: &Value) -> Vec<Guard> {
    guards_in(status, "retired_guards")
}

fn guards_in(status: &Value, key: &str) -> Vec<Guard> {
    let guard = |g: &Value| {
        Some(Guard {
            serial: g["serial"].as_u64()?,
            window: g["window"].as_u64()?,
            doc: g["page"]["doc"].as_str().map(String::from),
            element: g["page"]["element"].as_str().map(String::from),
            holder: g["page"]["holder"].as_str().map(String::from),
            pid: g["pid"].as_u64().map(|pid| pid as u32),
        })
    };
    status[key].as_array().into_iter().flatten().filter_map(guard).collect()
}

/// The guards that concern the window `id`: of it, or of another window of the same process (a page can open a window
/// of its own and show the secret there).
pub fn guards_of(guards: &[Guard], windows: &[WindowInfo], id: u64) -> Vec<Guard> {
    let pid = |id: u64| windows.iter().find(|w| w.id == id).and_then(|w| w.pid);
    let concerns = |g: &&Guard| g.window == id || pid(id).is_some_and(|p| g.pid.or_else(|| pid(g.window)) == Some(p));
    guards.iter().filter(concerns).cloned().collect()
}

/// Connects to the agent session's isolated AT-SPI bus and enforces session PID isolation and action budgets.
pub struct SessionA11y {
    pub screen: (i32, i32),
    pub scale: f64,
    pub supervisor_pid: Option<i32>,
    pub focus_serial: Option<u64>,
    /// How often the picture changed, as ri3 said before the look (see [`Look::drawn`]).
    pub drawn: Option<u64>,
    pub guards: Vec<Guard>,
    pub retired: Vec<Guard>,
    pub windows: Vec<WindowInfo>,
    atspi: Connection,
    verified_buses: HashMap<String, Option<u32>>,
    deadline: Instant,
}

impl SessionA11y {
    async fn connect(session: &str, require_control: bool) -> Result<SessionA11y, Failure> {
        Self::connect_with_budget(session, require_control, ACTION_DEADLINE, CALL_TIMEOUT).await
    }

    async fn connect_with_budget(
        session: &str,
        require_control: bool,
        budget: Duration,
        call_timeout: Duration,
    ) -> Result<SessionA11y, Failure> {
        Self::connect_to(session, require_control, budget, call_timeout, true).await
    }

    /// `enable`: also switch accessibility on, which a session with a secret's guard has on already.
    async fn connect_to(
        session: &str,
        require_control: bool,
        budget: Duration,
        call_timeout: Duration,
        enable: bool,
    ) -> Result<SessionA11y, Failure> {
        let deadline = Instant::now() + budget;
        let status = to_session(session, json!({ "action": "status", "own_titles": true }))?;
        if status["success"] != true {
            let code = status["code"].as_str().unwrap_or("failed");
            let msg = status["error"].as_str().unwrap_or("session status failed");
            return Err(Failure::new(static_code(code), msg));
        }
        if require_control && status["user_in_control"] == true {
            return Err(Failure::new(
                "user_in_control",
                "the user is in control of the session; wait until they are done",
            ));
        }
        let Some(dbus_address) = status["dbus_address"].as_str().filter(|s| !s.is_empty()) else {
            return Err(Failure::new(
                "a11y_unavailable",
                "this session has no isolated accessibility bus (start a session with `session_start`)",
            ));
        };
        let supervisor_pid = status["supervisor_pid"].as_i64().map(|p| p as i32);
        let focus_serial = status["focus_serial"].as_u64();
        let drawn = status["drawn"].as_u64();
        let guards = guards(&status);
        let retired = retired_guards(&status);
        let screen = status["screen"]
            .as_array()
            .and_then(|a| Some((a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32)))
            .unwrap_or((1280, 800));
        let scale = status["scale"].as_f64().unwrap_or(1.0);

        let win_reply = to_session(session, json!({ "action": "windows", "own_titles": true }))?;
        if win_reply["success"] != true {
            return Err(Failure::new("failed", "could not list session windows"));
        }
        let windows: Vec<WindowInfo> = win_reply["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(WindowInfo::from_value)
            .collect();

        let session_bus = crate::bus::connect(dbus_address, call_timeout)
            .await
            .map_err(|e| Failure::new("a11y_unavailable", format!("cannot connect to the session D-Bus: {e}")))?;

        // Ensure AT-SPI is enabled on this isolated session bus (never touches the user's bus).
        if enable
            && let Ok(props) = Proxy::new(&session_bus, "org.a11y.Bus", "/org/a11y/bus", "org.freedesktop.DBus.Properties").await {
            let _: zbus::Result<()> = props.call("Set", &("org.a11y.Status", "IsEnabled", zbus::Variant::from(true))).await;
            let _: zbus::Result<()> =
                props.call("Set", &("org.a11y.Status", "ScreenReaderEnabled", zbus::Variant::from(true))).await;
        }

        let bus_proxy = Proxy::new(&session_bus, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
            .await
            .map_err(|e| Failure::new("a11y_unavailable", format!("cannot reach org.a11y.Bus: {e}")))?;
        let atspi_address: String = bus_proxy
            .call("GetAddress", &())
            .await
            .map_err(|e| Failure::new("a11y_unavailable", format!("org.a11y.Bus.GetAddress failed: {e}")))?;
        if atspi_address.is_empty() {
            return Err(Failure::new("a11y_unavailable", "the session accessibility bus returned an empty address"));
        }

        let atspi = crate::bus::connect(&atspi_address, call_timeout)
            .await
            .map_err(|e| Failure::new("a11y_unavailable", format!("cannot connect to the session AT-SPI bus: {e}")))?;

        Ok(SessionA11y {
            screen,
            scale,
            supervisor_pid,
            focus_serial,
            drawn,
            guards,
            retired,
            windows,
            atspi,
            verified_buses: HashMap::new(),
            deadline,
        })
    }

    /// Refreshes window list, focus serial, and secret guards from ri3 without reconnecting to D-Bus.
    fn refresh(&mut self, session: &str) -> Result<(), Failure> {
        let status = to_session(session, json!({ "action": "status", "own_titles": true }))?;
        if status["success"] != true {
            let code = status["code"].as_str().unwrap_or("failed");
            let msg = status["error"].as_str().unwrap_or("session status failed");
            return Err(Failure::new(static_code(code), msg));
        }
        self.focus_serial = status["focus_serial"].as_u64();
        self.guards = guards(&status);
        self.retired = retired_guards(&status);
        let win_reply = to_session(session, json!({ "action": "windows", "own_titles": true }))?;
        if win_reply["success"] == true {
            self.windows = win_reply["windows"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(WindowInfo::from_value)
                .collect();
        }
        Ok(())
    }

    fn is_expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// The guards that concern `window`: of it, or of another window of its process, which a page can open and fill.
    fn guards_of(&self, window: &WindowInfo) -> Vec<Guard> {
        guards_of(&self.guards, &self.windows, window.id)
    }

    /// Returns the PID of `bus_name` on the AT-SPI bus only if that process belongs to this agent session (either it
    /// owns a window in the session or is a descendant of the session supervisor). Foreign processes are rejected.
    async fn session_pid_for_bus(&mut self, bus_name: &str) -> Option<u32> {
        if let Some(cached) = self.verified_buses.get(bus_name) {
            return *cached;
        }
        let pid = self.bus_pid(bus_name).await;
        let allowed = pid.filter(|&pid| {
            self.windows.iter().any(|w| w.pid == Some(pid))
                || self.supervisor_pid.is_some_and(|sup| is_descendant_of(pid as i32, sup))
        });
        self.verified_buses.insert(bus_name.to_string(), allowed);
        allowed
    }

    async fn bus_pid(&self, bus_name: &str) -> Option<u32> {
        let dbus = Proxy::new(&self.atspi, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus")
            .await
            .ok()?;
        dbus.call::<_, _, u32>("GetConnectionUnixProcessID", &(bus_name,)).await.ok()
    }

    fn target_window(&self, window_id: Option<u64>) -> Result<WindowInfo, Failure> {
        match window_id {
            Some(id) => self
                .windows
                .iter()
                .find(|w| w.id == id)
                .cloned()
                .ok_or_else(|| Failure::new("not_found", format!("no window with id {id} in this session"))),
            None => self
                .windows
                .iter()
                .find(|w| w.focused)
                .cloned()
                .ok_or_else(|| Failure::new("not_found", "no window has the focus in this session")),
        }
    }

    /// Whether a pinned batch may touch `window` (see [`Pinned`]).
    fn pin_allows(&self, pin: Pinned, window: &WindowInfo) -> bool {
        window.id == pin.window || (pin.allow_dialogs && is_dialog_of(&self.windows, window, pin.window))
    }

    /// Refuses an element's `window` that a pinned batch may not touch; one it acts on has to have the focus.
    fn check_pin(&self, params: &Value, window: &WindowInfo, access: Access) -> Result<(), Failure> {
        let Some(pin) = Pinned::from_params(params) else { return Ok(()) };
        if !self.windows.iter().any(|w| w.id == pin.window) {
            return Err(Failure::new("window_gone", "the batch's window went away; nothing was done"));
        }
        if !self.pin_allows(pin, window) || (access == Access::Write && !window.focused) {
            return Err(pin.refused());
        }
        Ok(())
    }

    /// The window an AT-SPI action looks for elements in: `window` if given, else the one with the focus; in a pinned
    /// batch only one it may touch (see [`Pinned`]).
    fn action_window(&self, params: &Value, access: Access) -> Result<WindowInfo, Failure> {
        let explicit = params["window"].as_u64();
        let window = match (Pinned::from_params(params), explicit) {
            (Some(pin), None) => {
                self.windows.iter().find(|w| w.focused).cloned().ok_or_else(|| pin.refused())?
            }
            _ => self.target_window(explicit)?,
        };
        self.check_pin(params, &window, access)?;
        Ok(window)
    }

    /// Lists all AT-SPI applications that belong to this session, with `(bus_name, root_path, pid)`.
    async fn session_apps(&mut self) -> Result<Vec<(String, String, u32)>, Failure> {
        let children: Vec<(String, OwnedObjectPath)> = self
            .call(REGISTRY_DEST, REGISTRY_ROOT, IFACE_ACCESSIBLE, "GetChildren", &())
            .await
            .ok_or_else(|| Failure::new("a11y_unavailable", "cannot list the applications on the AT-SPI bus"))?;
        let mut apps = Vec::new();
        for (bus, path) in children {
            if path.as_str() == ATSPI_NULL_PATH {
                continue;
            }
            if let Some(pid) = self.session_pid_for_bus(&bus).await {
                apps.push((bus, path.to_string(), pid));
            }
        }
        Ok(apps)
    }

    /// Matches a session window to its AT-SPI frame `(bus_name, frame_path, frame_origin)`, for looking at it and acting
    /// on its elements. Refuses with `ambiguous_window` whenever multiple windows of the same process share the same title
    /// or multiple AT-SPI frames match equally.
    async fn frame_for_window(&mut self, window: &WindowInfo) -> Result<Option<(String, String, Placement)>, Failure> {
        if let Some(pid) = window.pid {
            let same_pid: Vec<&WindowInfo> = self.windows.iter().filter(|w| w.pid == Some(pid)).collect();
            // An untitled one (a GTK question) by what is left (see `bind_frame`).
            if same_pid.len() > 1 && window.title.as_deref().unwrap_or("").is_empty() {
                let Some((fbus, fpath)) = self.bound_frame(window, true).await? else { return Ok(None) };
                let origin = self.get_extents(&fbus, &fpath).await.map(|(x, y, _, _)| (x, y)).unwrap_or((0, 0));
                return Ok(Some((fbus, fpath, Placement { frame_origin: origin, web: None })));
            }
            if same_pid.len() > 1 {
                let target_title = window.title.as_deref().unwrap_or("");
                let same_title = same_pid.iter().filter(|w| w.title.as_deref().unwrap_or("") == target_title).count();
                if same_title > 1 || target_title.is_empty() {
                    return Err(Failure::new(
                        "ambiguous_window",
                        "multiple windows of the same application share the same title",
                    ));
                }
            }
        }

        let apps = self.session_apps().await?;
        let mut candidates = Vec::new();
        for (bus, app_path, app_pid) in apps {
            let pid_matches = window.pid == Some(app_pid);
            let app_name = self.get_name(&bus, &app_path).await.unwrap_or_default();
            let app_id_matches = window
                .app_id
                .as_deref()
                .is_some_and(|id| app_name.eq_ignore_ascii_case(id) || id.to_ascii_lowercase().contains(&app_name.to_ascii_lowercase()));

            let frames = self.get_children(&bus, &app_path).await;
            for (fbus, fpath) in frames {
                let states = self.get_states(&fbus, &fpath).await;
                if states.is_defunct() {
                    continue;
                }
                let fname = self.get_name(&fbus, &fpath).await.unwrap_or_default();
                let title = window.title.as_deref().unwrap_or("");
                let exact_title = !title.is_empty() && fname == title;
                let partial_title = !exact_title && !title.is_empty() && !fname.is_empty() && (fname.contains(title) || title.contains(&fname));
                if !pid_matches && !exact_title && !partial_title && !app_id_matches {
                    continue;
                }
                candidates.push(FrameCandidate {
                    bus: fbus,
                    path: fpath,
                    pid_matches,
                    exact_title,
                    partial_title,
                    app_id_matches,
                    visible: states.is_visible(),
                });
            }
        }
        let Some((fbus, fpath)) = pick_unique_frame(&candidates)? else { return Ok(None) };
        let origin = self.get_extents(&fbus, &fpath).await.map(|(x, y, _, _)| (x, y)).unwrap_or((0, 0));
        Ok(Some((fbus, fpath, Placement { frame_origin: origin, web: None })))
    }

    /// The AT-SPI frame of a window a secret is typed into, only if it is bound to that window beyond doubt (see
    /// [`bind_frame`]). `None`: the window's process has no accessibility tree.
    async fn secret_frame(&mut self, window: &WindowInfo) -> Result<Option<(String, String)>, Failure> {
        self.bound_frame(window, false).await
    }

    /// The frame a pinned batch looks for elements in (see [`Pinned`]): only the one bound to the window beyond doubt
    /// ([`bind_frame`]), also for an untitled dialog that is the only untitled window of its process. Elsewhere the
    /// best match ([`SessionA11y::frame_for_window`]).
    async fn frame_of(&mut self, window: &WindowInfo, params: &Value) -> Result<Option<(String, String, Placement)>, Failure> {
        if Pinned::from_params(params).is_none() {
            return self.frame_for_window(window).await;
        }
        let Some((fbus, fpath)) = self.bound_frame(window, true).await? else { return Ok(None) };
        let origin = self.get_extents(&fbus, &fpath).await.map(|(x, y, _, _)| (x, y)).unwrap_or((0, 0));
        Ok(Some((fbus, fpath, Placement { frame_origin: origin, web: None })))
    }

    /// Where a search for elements starts in a window's frame: with `document: true` the web page it shows (its
    /// document), without the browser's own tabs, toolbar and menus.
    async fn search_root(&self, params: &Value, frame: (String, String)) -> Result<(String, String), Failure> {
        if params["document"] != true {
            return Ok(frame);
        }
        let mut visited = 0usize;
        let mut seen = HashSet::new();
        match find_top_document(self, &frame.0, &frame.1, 0, &mut visited, &mut seen).await {
            Scan::Found(document) => Ok(document),
            Scan::Absent => Err(Failure::new("not_found", "this window shows no web page (document: true)")),
            Scan::Unknown => Err(Failure::new("a11y_unavailable", "could not find the web page in the accessibility tree in time")),
        }
    }

    /// The live frame of `window`'s process bound to it (see [`bind_frame`]); `untitled`: also where it has no title.
    async fn bound_frame(&mut self, window: &WindowInfo, untitled: bool) -> Result<Option<(String, String)>, Failure> {
        let mut frames = Vec::new();
        for (bus, app_path, app_pid) in self.session_apps().await? {
            if Some(app_pid) != window.pid {
                continue;
            }
            for (fbus, fpath) in self.get_children(&bus, &app_path).await {
                if self.get_states(&fbus, &fpath).await.is_defunct() {
                    continue;
                }
                let name = self.get_name(&fbus, &fpath).await;
                frames.push((fbus, fpath, name));
            }
        }
        if self.is_expired() {
            return Err(Failure::new("timeout", "timed out looking for the window in the accessibility tree"));
        }
        bind_frame(&self.windows, window, frames, untitled)
    }

    /// Maps an AT-SPI element rect (in AT-SPI desktop coordinates) into screenshot pixels of the session.
    fn map_rect(&self, window: &WindowInfo, place: Placement, ext: (i32, i32, i32, i32)) -> Option<[i32; 4]> {
        let frame_origin = place.frame_origin;
        let (ex, ey, ew, eh) = place.web.map_or(ext, |web| web.map(ext));
        if ew <= 0 || eh <= 0 {
            return None;
        }
        // In floating point: GTK on X11 places what it has not laid out at i32::MIN.
        let sx = (window.surface_origin.0 + (f64::from(ex) - f64::from(frame_origin.0)) * self.scale).round() as i32;
        let sy = (window.surface_origin.1 + (f64::from(ey) - f64::from(frame_origin.1)) * self.scale).round() as i32;
        let sw = (f64::from(ew) * self.scale).round() as i32;
        let sh = (f64::from(eh) * self.scale).round() as i32;
        Some([sx, sy, sw, sh])
    }

    /// The placement of a document's elements (see [`Placement`]): scaled if its extents and its holder's say so.
    async fn document_placement(&self, place: Placement, bus: &str, path: &str) -> Placement {
        if place.web.is_some() {
            return place;
        }
        let Some(doc) = self.get_extents(bus, path).await else { return place };
        let Some((hbus, hpath)) = self.get_parent(bus, path).await else { return place };
        let Some(holder) = self.get_extents(&hbus, &hpath).await else { return place };
        Placement { web: WebScale::of(doc, holder), ..place }
    }

    /// Finds the confirmed window and frame origin for an arbitrary `(bus_name, path)` by walking up its `Parent`
    /// chain. Requires a confirmed window frame and matching PID/title window with NO fallback to an unrelated focused
    /// window, and checks `required_window` when specified. In a pinned batch (`params`) the frame has to be the one
    /// bound to the window beyond doubt ([`bind_frame`]).
    async fn window_for_node(
        &mut self,
        bus: &str,
        path: &str,
        required_window: Option<u64>,
        params: &Value,
    ) -> Result<(WindowInfo, Placement), Failure> {
        let Some(pid) = self.session_pid_for_bus(bus).await else {
            return Err(Failure::new("not_found", "element does not belong to this session"));
        };
        let mut cur_bus = bus.to_string();
        let mut cur_path = path.to_string();
        let mut seen = HashSet::new();
        // The window is the application's child the element is in, whatever its role (GTK's file chooser has `file
        // chooser`); without an application above, the outermost one with a window's role.
        let mut top: Option<(String, String)> = None;
        let mut outermost_window: Option<(String, String)> = None;
        let mut outermost_document: Option<(String, String)> = None;
        let mut reached_app = false;
        for _ in 0..MAX_DEPTH_LIMIT {
            if self.is_expired() {
                return Err(Failure::new("timeout", "timed out resolving element window"));
            }
            if !seen.insert((cur_bus.clone(), cur_path.clone())) {
                return Err(Failure::new("not_found", "accessibility parent cycle while resolving element window"));
            }
            let Some(role) = self.get_role_name(&cur_bus, &cur_path).await else {
                return Err(Failure::new("not_found", "element or ancestor no longer exists"));
            };
            if role == "application" {
                reached_app = true;
                break;
            }
            top = Some((cur_bus.clone(), cur_path.clone()));
            if is_window_role(&role) {
                outermost_window = top.clone();
            }
            if is_document_role(&role) {
                outermost_document = top.clone();
            }
            let Some((pbus, ppath)) = self.get_parent(&cur_bus, &cur_path).await else {
                break;
            };
            if ppath == ATSPI_NULL_PATH || ppath == cur_path || ppath == REGISTRY_ROOT {
                break;
            }
            cur_bus = pbus;
            cur_path = ppath;
        }
        let frame = if reached_app { top } else { outermost_window };
        let Some((fb, fp)) = frame else {
            return Err(Failure::new("not_found", "element is not anchored to a confirmed window frame"));
        };
        if params["document"] == true && outermost_document.is_none() {
            return Err(Failure::new("not_found", "the element is not part of a web page (document: true)"));
        }
        let frame_title = self.get_name(&fb, &fp).await.unwrap_or_default();
        let Some(win) = match_window_for_frame(&self.windows, pid, &frame_title, false)? else {
            return Err(Failure::new("not_found", "no matching window in this session owns this element"));
        };
        if let Some(expected_id) = required_window
            && win.id != expected_id
        {
            return Err(Failure::new("not_found", format!("element belongs to window {}, not window {expected_id}", win.id)));
        }
        // (A window the batch may not touch at all is refused by `check_pin` with `focus_changed`.)
        if let Some(pin) = Pinned::from_params(params)
            && self.pin_allows(pin, &win)
            && self.bound_frame(&win, true).await? != Some((fb.clone(), fp.clone()))
        {
            return Err(Failure::new("ambiguous_window", "the element's window cannot be told apart from another one"));
        }
        let frame_origin = self.get_extents(&fb, &fp).await.map(|(x, y, _, _)| (x, y)).unwrap_or((0, 0));
        let mut place = Placement { frame_origin, web: None };
        if let Some((dbus, dpath)) = outermost_document {
            place = self.document_placement(place, &dbus, &dpath).await;
        }
        Ok((win, place))
    }

    /// Of a node with `count` children, more than `limit`: `limit` of them from just before the first that is not above
    /// `window`'s part of the screen, with the index of the first. Found by halving, as children are laid out in their
    /// order (a page's paragraphs); `None` where their places do not tell (no extents, or the first is not above it).
    async fn children_on_screen(
        &self,
        window: &WindowInfo,
        place: Placement,
        bus: &str,
        path: &str,
        count: i32,
        limit: usize,
    ) -> Option<(usize, Vec<(String, String)>)> {
        let node = AtspiNode { a11y: self, bus, path };
        // Whether the child at `index`, or one of the few after it that has a place, is above the screen.
        let above = async |index: i32| -> Option<bool> {
            for i in index..(index + 4).min(count) {
                let Ok(Some((cbus, cpath))) = node.child_at(i).await else { return None };
                let cbus = if cbus.is_empty() { bus.to_string() } else { cbus };
                if let Some(ext) = self.get_extents(&cbus, &cpath).await
                    && let Some([_, y, _, h]) = self.map_rect(window, place, ext)
                {
                    return Some(y.saturating_add(h) <= 0);
                }
            }
            None
        };
        let (mut lo, mut hi) = (0, count);
        for _ in 0..32 {
            if lo >= hi || self.is_expired() {
                break;
            }
            let mid = lo + (hi - lo) / 2;
            match above(mid).await? {
                true => lo = mid + 1,
                false => hi = mid,
            }
        }
        let first = (lo as usize).saturating_sub(4);
        if first == 0 {
            return None;
        }
        let mut list = Vec::new();
        for index in first..(first + limit).min(count as usize) {
            match node.child_at(index as i32).await {
                Ok(Some((cbus, cpath))) => list.push((if cbus.is_empty() { bus.to_string() } else { cbus }, cpath)),
                _ => break,
            }
        }
        Some((first, list))
    }

    // ----- low-level AT-SPI helpers -----
    //
    // Every reply is taken apart only if it is small (`small`): an app, or a page through the size of its document, can
    // send one of up to 128 MiB, and one of many short entries costs far more memory once taken apart.

    async fn proxy<'a>(&self, bus: &'a str, path: &'a str, iface: &'a str) -> Option<Proxy<'a>> {
        if self.is_expired() {
            return None;
        }
        zbus::proxy::Builder::new(&self.atspi)
            .destination(bus)
            .path(path)
            .interface(iface)
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .ok()
    }

    /// Calls a method and takes the reply apart if it is small.
    async fn call<B, R>(&self, bus: &str, path: &str, iface: &str, method: &str, args: &B) -> Option<R>
    where
        B: serde::Serialize + zbus::DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        let proxy = self.proxy(bus, path, iface).await?;
        small(&proxy.call_method(method, args).await.ok()?)
    }

    /// Reads a property, if its value is small.
    async fn property<T>(&self, bus: &str, path: &str, iface: &str, name: &str) -> Option<T>
    where
        T: serde::de::DeserializeOwned + zbus::Type,
    {
        let variant: zbus::OwnedVariant = self.call(bus, path, IFACE_PROPERTIES, "Get", &(iface, name)).await?;
        zbus::wire::as_variant::deserialize_for_property(&variant).ok()
    }

    async fn get_name(&self, bus: &str, path: &str) -> Option<String> {
        self.property(bus, path, IFACE_ACCESSIBLE, "Name").await
    }

    async fn get_description(&self, bus: &str, path: &str) -> Option<String> {
        self.property(bus, path, IFACE_ACCESSIBLE, "Description").await
    }

    async fn get_role_name(&self, bus: &str, path: &str) -> Option<String> {
        self.call(bus, path, IFACE_ACCESSIBLE, "GetRoleName", &()).await
    }

    async fn get_states(&self, bus: &str, path: &str) -> StateSet {
        self.get_states_strict(bus, path).await.unwrap_or_default()
    }

    async fn get_states_strict(&self, bus: &str, path: &str) -> Option<StateSet> {
        let raw: Vec<u32> = self.call(bus, path, IFACE_ACCESSIBLE, "GetState", &()).await?;
        Some(StateSet::from_vec(&raw))
    }

    /// Whether an object is part of its app's accessibility tree: its parents lead up to the app. `Some(false)` if the
    /// object or one of its parents is gone (the app answered that there is no such object, or that it is defunct, or the
    /// app left the bus), or a parent has no parent of its own; `None` if that is unclear (no answer in time, a reply too
    /// large, a chain too long).
    async fn attached(&self, bus: &str, path: &str) -> Option<bool> {
        let (mut bus, mut path) = (bus.to_string(), path.to_string());
        for _ in 0..MAX_DEPTH_LIMIT {
            if path == REGISTRY_ROOT {
                return Some(true);
            }
            let states: Vec<u32> = match self.answer(&bus, &path, IFACE_ACCESSIBLE, "GetState", &()).await? {
                Some(states) => states,
                None => return Some(false),
            };
            if StateSet::from_vec(&states).is_defunct() {
                return Some(false);
            }
            let parent: zbus::OwnedVariant =
                match self.answer(&bus, &path, IFACE_PROPERTIES, "Get", &(IFACE_ACCESSIBLE, "Parent")).await? {
                    Some(parent) => parent,
                    None => return Some(false),
                };
            let (pbus, ppath): (String, OwnedObjectPath) = zbus::wire::as_variant::deserialize_for_property(&parent).ok()?;
            if ppath.as_str() == ATSPI_NULL_PATH {
                return Some(false);
            }
            if !pbus.is_empty() {
                bus = pbus;
            }
            path = ppath.to_string();
        }
        None
    }

    /// A method's answer: `Some(Some(reply))`, `Some(None)` if the app answered that there is no such object (or it left
    /// the bus), `None` if that is unclear.
    async fn answer<B, R>(&self, bus: &str, path: &str, iface: &str, method: &str, args: &B) -> Option<Option<R>>
    where
        B: serde::Serialize + zbus::DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        const GONE: [&str; 5] = [
            "org.freedesktop.DBus.Error.UnknownObject",
            "org.freedesktop.DBus.Error.UnknownMethod",
            "org.freedesktop.DBus.Error.UnknownInterface",
            "org.freedesktop.DBus.Error.ServiceUnknown",
            "org.freedesktop.DBus.Error.NameHasNoOwner",
        ];
        let proxy = self.proxy(bus, path, iface).await?;
        match proxy.call_method(method, args).await {
            Ok(reply) => small(&reply).map(Some),
            Err(err) if error_name(&err).is_some_and(|name| GONE.contains(&name.as_str())) => Some(None),
            Err(_) => None,
        }
    }

    async fn get_interfaces(&self, bus: &str, path: &str) -> Vec<String> {
        self.get_interfaces_strict(bus, path).await.unwrap_or_default()
    }

    async fn get_interfaces_strict(&self, bus: &str, path: &str) -> Option<Vec<String>> {
        self.call(bus, path, IFACE_ACCESSIBLE, "GetInterfaces", &()).await
    }

    /// At most `limit` children of `(bus, path)`, whether there are more, and whether that is unclear (see
    /// [`bounded_children`]).
    async fn get_children_capped(&self, bus: &str, path: &str, limit: usize) -> Children {
        let node = AtspiNode { a11y: self, bus, path };
        let mut children = bounded_children(&node, limit).await;
        for (b, _) in &mut children.list {
            if b.is_empty() {
                *b = bus.to_string();
            }
        }
        children.unclear |= self.is_expired();
        children
    }

    async fn get_children(&self, bus: &str, path: &str) -> Vec<(String, String)> {
        self.get_children_capped(bus, path, MAX_CHILDREN_PER_NODE).await.list
    }

    /// A method's reply as an answer: `Ok(Some(reply))`; `Ok(None)` if the app answered with an error (it has no such
    /// thing); `Err(Unclear)` if there was no answer in time, or one too large to take apart.
    async fn ask<B, R>(&self, bus: &str, path: &str, iface: &str, method: &str, args: &B) -> Result<Option<R>, Unclear>
    where
        B: serde::Serialize + zbus::DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        let proxy = self.proxy(bus, path, iface).await.ok_or(Unclear)?;
        match proxy.call_method(method, args).await {
            Ok(reply) => small(&reply).map(Some).ok_or(Unclear),
            Err(err) if error_name(&err).is_some() => Ok(None),
            Err(_) => Err(Unclear),
        }
    }

    async fn get_parent(&self, bus: &str, path: &str) -> Option<(String, String)> {
        let (pbus, ppath): (String, OwnedObjectPath) = self.property(bus, path, IFACE_ACCESSIBLE, "Parent").await?;
        if ppath.as_str() == ATSPI_NULL_PATH {
            return None;
        }
        Some((if pbus.is_empty() { bus.to_string() } else { pbus }, ppath.to_string()))
    }

    async fn get_extents(&self, bus: &str, path: &str) -> Option<(i32, i32, i32, i32)> {
        // 0 = ATSPI_COORD_TYPE_SCREEN
        self.call(bus, path, IFACE_COMPONENT, "GetExtents", &(0u32,)).await
    }

    /// The selection of a text field, `(start, end)` in characters, or where the text cursor is if nothing is selected.
    async fn text_selection(&self, bus: &str, path: &str) -> Option<(usize, usize)> {
        let selections: i32 = self.call(bus, path, IFACE_TEXT, "GetNSelections", &()).await?;
        if selections > 0 {
            let (start, end): (i32, i32) = self.call(bus, path, IFACE_TEXT, "GetSelection", &(0i32,)).await?;
            let (start, end) = (start.min(end), start.max(end));
            return Some((usize::try_from(start).ok()?, usize::try_from(end).ok()?));
        }
        let caret: i32 = self.property(bus, path, IFACE_TEXT, "CaretOffset").await?;
        let caret = usize::try_from(caret).ok()?;
        Some((caret, caret))
    }

    /// How many characters a text field has (also a password field: no text is read).
    async fn get_character_count(&self, bus: &str, path: &str) -> Option<i32> {
        self.property(bus, path, IFACE_TEXT, "CharacterCount").await
    }

    async fn get_text(&self, bus: &str, path: &str, max_chars: usize) -> Option<String> {
        let count = self.get_character_count(bus, path).await?;
        if count <= 0 {
            return None;
        }
        let end = count.min((max_chars + 16) as i32);
        let raw: String = self.call(bus, path, IFACE_TEXT, "GetText", &(0i32, end)).await?;
        // Strip U+FFFC (Object Replacement Character used by ATK/Chromium for embedded children).
        let cleaned = raw.replace('\u{fffc}', "").trim().to_string();
        if cleaned.is_empty() { None } else { Some(truncate_text(&cleaned, max_chars)) }
    }

    async fn get_value(&self, bus: &str, path: &str) -> Option<Value> {
        let current: f64 = self.property(bus, path, IFACE_VALUE, "CurrentValue").await?;
        let min: Option<f64> = self.property(bus, path, IFACE_VALUE, "MinimumValue").await;
        let max: Option<f64> = self.property(bus, path, IFACE_VALUE, "MaximumValue").await;
        let mut obj = json!({ "current": current });
        if let Some(min) = min {
            obj["min"] = json!(min);
        }
        if let Some(max) = max {
            obj["max"] = json!(max);
        }
        Some(obj)
    }

    async fn get_actions(&self, bus: &str, path: &str) -> Vec<String> {
        let actions: Option<Vec<(String, String, String)>> = self.call(bus, path, IFACE_ACTION, "GetActions", &()).await;
        if let Some(actions) = actions {
            return actions.into_iter().map(|(name, _, _)| name).collect();
        }
        let n: i32 = self.property(bus, path, IFACE_ACTION, "NActions").await.unwrap_or(0);
        let mut out = Vec::new();
        for i in 0..n.clamp(0, 16) {
            if let Some(name) = self.call::<_, String>(bus, path, IFACE_ACTION, "GetName", &(i,)).await {
                out.push(name);
            }
        }
        out
    }

    async fn get_document_url(&self, bus: &str, path: &str) -> Option<String> {
        let attrs: Option<HashMap<String, String>> = self.call(bus, path, IFACE_DOCUMENT, "GetAttributes", &()).await;
        if let Some(attrs) = attrs {
            for key in ["DocURL", "URI", "url", "uri"] {
                if let Some(val) = attrs.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    return Some(val.to_string());
                }
            }
        }
        for key in ["DocURL", "URI"] {
            if let Some(val) = self.call::<_, String>(bus, path, IFACE_DOCUMENT, "GetAttributeValue", &(key,)).await {
                let val = val.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
        None
    }

    async fn do_action(&self, bus: &str, path: &str, index: i32) -> Result<bool, String> {
        self.call(bus, path, IFACE_ACTION, "DoAction", &(index,)).await.ok_or_else(|| "DoAction failed".to_string())
    }

    /// The `index`th selected child of a `Selection`.
    async fn selected_child(&self, bus: &str, path: &str, index: i32) -> Option<(String, String)> {
        let (cbus, cpath): (String, OwnedObjectPath) = self.call(bus, path, IFACE_SELECTION, "GetSelectedChild", &(index,)).await?;
        if cpath.as_str() == ATSPI_NULL_PATH {
            return None;
        }
        Some((if cbus.is_empty() { bus.to_string() } else { cbus }, cpath.to_string()))
    }

    async fn grab_focus(&self, bus: &str, path: &str) -> Result<bool, String> {
        self.call(bus, path, IFACE_COMPONENT, "GrabFocus", &()).await.ok_or_else(|| "GrabFocus failed".to_string())
    }

    async fn set_text_contents(&self, bus: &str, path: &str, text: &str) -> Result<bool, String> {
        self.call(bus, path, IFACE_EDITABLE_TEXT, "SetTextContents", &(text,))
            .await
            .ok_or_else(|| "SetTextContents failed".to_string())
    }
}

/// The name of the D-Bus error an app answered with; none for a failure without an answer (no reply in time, a broken
/// connection). zbus gives the errors of `org.freedesktop.DBus` as its own kind.
fn error_name(err: &zbus::Error) -> Option<String> {
    match err {
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        zbus::Error::FDO(err) => Some(zbus::DBusError::name(err.as_ref()).to_string()),
        _ => None,
    }
}

/// A reply's body, taken apart only if it is at most [`MAX_REPLY`] bytes.
fn small<R>(reply: &zbus::Message) -> Option<R>
where
    R: for<'d> zbus::wire::DynamicDeserialize<'d>,
{
    let body = reply.body();
    if body.len() > MAX_REPLY {
        return None;
    }
    body.deserialize().ok()
}

/// No clear answer: none in time, or one too large to take apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Unclear;

/// Where children come from: an AT-SPI node, or a stand-in in tests.
trait ChildSource {
    /// `ChildCount`; `Ok(None)` if the node does not say.
    async fn child_count(&self) -> Result<Option<i32>, Unclear>;
    /// `GetChildren`, unless its reply is too large to take apart.
    async fn all_children(&self) -> Option<Vec<(String, String)>>;
    /// `GetChildAtIndex`; `Ok(None)` if there is no such child.
    async fn child_at(&self, index: i32) -> Result<Option<(String, String)>, Unclear>;
}

struct AtspiNode<'a> {
    a11y: &'a SessionA11y,
    bus: &'a str,
    path: &'a str,
}

impl ChildSource for AtspiNode<'_> {
    async fn child_count(&self) -> Result<Option<i32>, Unclear> {
        let count: Option<zbus::OwnedVariant> =
            self.a11y.ask(self.bus, self.path, IFACE_PROPERTIES, "Get", &(IFACE_ACCESSIBLE, "ChildCount")).await?;
        count.map(|v| zbus::wire::as_variant::deserialize_for_property(&v).map_err(|_| Unclear)).transpose()
    }

    async fn all_children(&self) -> Option<Vec<(String, String)>> {
        let children: Vec<(String, OwnedObjectPath)> =
            self.a11y.call(self.bus, self.path, IFACE_ACCESSIBLE, "GetChildren", &()).await?;
        Some(children.into_iter().filter(|(_, p)| p.as_str() != ATSPI_NULL_PATH).map(|(b, p)| (b, p.to_string())).collect())
    }

    async fn child_at(&self, index: i32) -> Result<Option<(String, String)>, Unclear> {
        if self.a11y.is_expired() {
            return Err(Unclear);
        }
        let child: Option<(String, OwnedObjectPath)> =
            self.a11y.ask(self.bus, self.path, IFACE_ACCESSIBLE, "GetChildAtIndex", &(index,)).await?;
        Ok(child.filter(|(_, p)| p.as_str() != ATSPI_NULL_PATH).map(|(b, p)| (b, p.to_string())))
    }
}

/// Children of a node, as far as they were read.
#[derive(Debug, Default)]
struct Children {
    list: Vec<(String, String)>,
    /// It has more than were read.
    more: bool,
    /// Whether it has others is not clear: an answer did not come, or fewer came than it said it has.
    unclear: bool,
}

/// At most `limit` children of a node, and whether it has more. A node that says it has no more than `limit` children
/// gives them all at once, if the reply is small; one with more, one that does not say, and one whose answer does not fit
/// what it said, one by one up to `limit`. So neither a page with a huge document nor an app that lies costs more than
/// `limit` small replies. Where answers did not come, or fewer children than it said, the list is marked unclear.
async fn bounded_children<S: ChildSource>(node: &S, limit: usize) -> Children {
    let mut children = Children::default();
    let count = node.child_count().await.unwrap_or_else(|Unclear| {
        children.unclear = true;
        None
    });
    if let Some(n) = count {
        if n <= 0 {
            return children;
        }
        if n as usize <= limit
            && let Some(all) = node.all_children().await
            && all.len() == n as usize
        {
            children.list = all;
            return children;
        }
    }
    for index in 0..limit.min(i32::MAX as usize) {
        match node.child_at(index as i32).await {
            Ok(Some(child)) => children.list.push(child),
            Ok(None) => {
                children.unclear |= count.is_some_and(|n| children.list.len() < (n as usize).min(limit));
                return children;
            }
            Err(Unclear) => {
                children.unclear = true;
                return children;
            }
        }
    }
    // One more says whether there are more than `limit`.
    children.more = count.is_some_and(|n| n as usize > limit)
        || match node.child_at(limit as i32).await {
            Ok(child) => child.is_some(),
            Err(Unclear) => {
                children.unclear = true;
                false
            }
        };
    children
}

/// Options controlling `elements` traversal and filtering.
struct ElementsOpts {
    window_id: Option<u64>,
    role: Option<String>,
    name: Option<String>,
    interactive: bool,
    include_hidden: bool,
    tree: bool,
    /// Only the web page's document, without the browser's own controls.
    document: bool,
    max_elements: usize,
    max_depth: usize,
    max_text: usize,
}

impl ElementsOpts {
    fn from_params(params: &Value) -> ElementsOpts {
        let max_elements = params["max_elements"]
            .as_u64()
            .map(|n| (n as usize).clamp(1, MAX_ELEMENTS_LIMIT))
            .unwrap_or(DEFAULT_MAX_ELEMENTS);
        let max_depth = params["max_depth"]
            .as_u64()
            .map(|n| (n as usize).clamp(1, MAX_DEPTH_LIMIT))
            .unwrap_or(DEFAULT_MAX_DEPTH);
        let max_text = params["max_text"]
            .as_u64()
            .map(|n| (n as usize).clamp(16, MAX_TEXT_LIMIT))
            .unwrap_or(DEFAULT_MAX_TEXT);
        ElementsOpts {
            window_id: params["window"].as_u64(),
            role: params["role"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()),
            name: params["name"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()),
            interactive: params["interactive"] == true,
            include_hidden: params["include_hidden"] == true,
            tree: params["tree"] == true,
            document: params["document"] == true,
            max_elements,
            max_depth,
            max_text,
        }
    }

    fn has_filter(&self) -> bool {
        self.role.is_some() || self.name.is_some() || self.interactive
    }
}

#[derive(Clone)]
struct NodeData {
    bus: String,
    path: String,
    id: String,
    role: String,
    name: String,
    description: Option<String>,
    text: Option<String>,
    value: Option<Value>,
    states: StateSet,
    rect: Option<[i32; 4]>,
    actions: Vec<String>,
    interfaces: Vec<String>,
    url: Option<String>,
    /// How its children's coordinates map to the screen.
    place: Placement,
}

impl NodeData {
    fn is_interactive(&self) -> bool {
        self.states.has(STATE_FOCUSABLE)
            || self.states.is_editable()
            || !self.actions.iter().all(String::is_empty)
            || is_interactive_role(&self.role)
    }

    fn matches(&self, role_filter: Option<&str>, name_filter: Option<&str>, interactive_only: bool) -> bool {
        if let Some(rf) = role_filter
            && !self.role.to_ascii_lowercase().contains(rf)
        {
            return false;
        }
        if let Some(nf) = name_filter {
            let in_name = self.name.to_ascii_lowercase().contains(nf);
            let in_desc = self.description.as_deref().is_some_and(|d| d.to_ascii_lowercase().contains(nf));
            let in_text = self.text.as_deref().is_some_and(|t| t.to_ascii_lowercase().contains(nf));
            if !in_name && !in_desc && !in_text {
                return false;
            }
        }
        !interactive_only || self.is_interactive()
    }

    /// Whether it has a value of its own (see [`Prefer::Value`]).
    fn has_value(&self) -> bool {
        self.states.is_editable()
            || self.interfaces.iter().any(|i| i == IFACE_EDITABLE_TEXT || i == IFACE_VALUE)
            || is_editable_role(&self.role)
            || is_choice_role(&self.role)
            || matches!(self.role.as_str(), "slider" | "scroll bar" | "progress bar" | "status" | "level bar")
    }

    fn is_empty_structural(&self) -> bool {
        is_structural_role(&self.role)
            && self.name.is_empty()
            && self.description.is_none()
            && self.text.is_none()
            && self.value.is_none()
            && self.url.is_none()
            && !self.states.is_focused()
            && !self.states.is_editable()
    }

    fn to_json(&self, depth: Option<usize>) -> Value {
        let mut obj = json!({
            "id": self.id,
            "role": self.role,
            "name": self.name,
            "states": self.states.names(),
        });
        if let Some(desc) = &self.description {
            obj["description"] = json!(desc);
        }
        if let Some(text) = &self.text {
            obj["text"] = json!(text);
        }
        if let Some(val) = &self.value {
            obj["value"] = val.clone();
        }
        if let Some(rect) = self.rect {
            obj["rect"] = json!(rect);
        }
        let non_empty_actions: Vec<&str> = self.actions.iter().map(String::as_str).filter(|a| !a.is_empty()).collect();
        if !non_empty_actions.is_empty() {
            obj["actions"] = json!(non_empty_actions);
        }
        if let Some(url) = &self.url {
            obj["url"] = json!(url);
        }
        if let Some(depth) = depth {
            obj["depth"] = json!(depth);
        }
        obj
    }
}

/// Roles of the windows of an app, its children in the tree.
fn is_window_role(role: &str) -> bool {
    matches!(role, "frame" | "dialog" | "window" | "alert" | "file chooser" | "color chooser" | "font chooser")
}

fn is_document_role(role: &str) -> bool {
    matches!(role, "document web" | "document frame" | "document email" | "document presentation" | "document spreadsheet" | "document text")
}

fn is_structural_role(role: &str) -> bool {
    matches!(
        role,
        "panel"
            | "filler"
            | "section"
            | "grouping"
            | "generic"
            | "scroll pane"
            | "viewport"
            | "layered pane"
            | "root pane"
            | "form"
            | "html container"
            | "paragraph"
            | "div"
            | "redundant object"
            | "notification"
    )
}

fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "push button"
            | "toggle button"
            | "check box"
            | "radio button"
            | "link"
            | "entry"
            | "text"
            | "password text"
            | "combo box"
            | "spin button"
            | "slider"
            | "menu item"
            | "check menu item"
            | "radio menu item"
            | "page tab"
            | "switch"
            | "list item"
            | "tree item"
            | "table cell"
    )
}

/// Controls whose value is the option chosen in them.
fn is_choice_role(role: &str) -> bool {
    matches!(role, "combo box" | "list box" | "list" | "menu button" | "tree" | "tree table" | "page tab list")
}

fn is_editable_role(role: &str) -> bool {
    matches!(role, "entry" | "text" | "password text" | "spin button" | "combo box")
}

async fn read_node(
    a11y: &SessionA11y,
    window: &WindowInfo,
    place: Placement,
    bus: &str,
    path: &str,
    max_text: usize,
) -> Option<NodeData> {
    let states = a11y.get_states(bus, path).await;
    if states.is_defunct() {
        return None;
    }
    let role = a11y.get_role_name(bus, path).await?;
    // A web page's elements, the document's own rect included, are placed by its scale.
    let place = if is_document_role(&role) { a11y.document_placement(place, bus, path).await } else { place };
    let name = a11y.get_name(bus, path).await.unwrap_or_default();
    let description = a11y
        .get_description(bus, path)
        .await
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| truncate_text(&s, max_text));
    let interfaces = a11y.get_interfaces(bus, path).await;
    let has = |iface: &str| interfaces.iter().any(|i| i == iface);

    let rect = if has(IFACE_COMPONENT) {
        a11y.get_extents(bus, path).await.and_then(|ext| a11y.map_rect(window, place, ext))
    } else {
        None
    };

    // Never read Text.GetText or Value from password fields to avoid leaking password text.
    let text = if role != "password text" && has(IFACE_TEXT) {
        a11y.get_text(bus, path, max_text).await.filter(|t| states.is_editable() || t != &name)
    } else {
        None
    };

    let value = if role != "password text" && has(IFACE_VALUE) { a11y.get_value(bus, path).await } else { None };
    let actions = if has(IFACE_ACTION) { a11y.get_actions(bus, path).await } else { Vec::new() };
    let url = if is_document_role(&role) && has(IFACE_DOCUMENT) {
        a11y.get_document_url(bus, path).await
    } else {
        None
    };

    Some(NodeData {
        bus: bus.to_string(),
        path: path.to_string(),
        id: encode_id(bus, path),
        role,
        name,
        description,
        text,
        value,
        states,
        rect,
        actions,
        interfaces,
        url,
        place,
    })
}

/// A node a walk of the tree looks at (see [`ScreenFirst`]).
#[derive(Clone)]
struct Visit {
    bus: String,
    path: String,
    depth: usize,
    /// How its coordinates map to the screen: its parent's, until it is a document whose own is read.
    place: Placement,
    /// Its place in document order: the child indices from where the walk began.
    order: Vec<u32>,
    /// The name of its nearest named ancestor (`elements` leaves out text that only repeats it).
    parent_name: Option<String>,
    /// Its states where they were read already: it waited for the second pass.
    states: Option<StateSet>,
    /// Only the children of a large node that were not read before (those on the screen were).
    rest: bool,
}

impl Visit {
    fn root(bus: &str, path: &str, place: Placement) -> Visit {
        Visit {
            bus: bus.to_string(),
            path: path.to_string(),
            depth: 0,
            place,
            order: Vec::new(),
            parent_name: None,
            states: None,
            rest: false,
        }
    }

    /// Whether it is on the screen, as far as its app says (`showing`).
    fn shown(states: StateSet) -> bool {
        states.has(STATE_SHOWING)
    }
}

/// Walks an accessibility tree what is on the screen first, depth first in document order. Nodes that are not shown
/// (Chromium takes `showing` from what is scrolled out of its page or out of a box in it) wait until everything shown
/// was seen, and come then in document order; of a node with more children than are read of one
/// ([`MAX_CHILDREN_PER_NODE`]) those on the screen are found by where they are (in the order of the page's layout) and
/// read first, the others in the second pass. So a heading on the screen at the end of a long article is found within
/// the bounds of a walk, which the article's start, its table of contents and the first 256 paragraphs of one
/// container used up before (round 4: `truncated`, not found). Apps that show all they have (GTK) are walked as before.
///
/// A node's own `showing` does not say that nothing in it is on the screen: Chromium takes it from the node's box, and
/// what overflows a box is drawn outside it. On Wikipedia the page's whole content is in a box as high as the window at
/// the top of the page, which is not shown while its content, scrolled to its end, is (round 6: the heading at the end
/// was not found). So a node that is not shown, unless it lies below or right of the screen (where what overflows it
/// goes too), is looked into first: one with a shown child is walked at once ([`ScreenFirst::peek`]).
struct ScreenFirst {
    stack: Vec<Visit>,
    later: std::collections::VecDeque<Visit>,
    second: bool,
    seen: HashSet<(String, String)>,
    /// Nodes looked at (each costs a call at least).
    visited: usize,
    /// Parts of the tree were not read: a node with more children than are read, or one that did not answer in full.
    cut: bool,
    /// A node at the greatest depth had children, which were not read.
    deep: bool,
    include_hidden: bool,
    max_depth: usize,
    /// Children of nodes that are not shown still to be looked at for one that is (see [`ScreenFirst::peek`]).
    peeks: usize,
}

/// Of a node that is not shown, at most so many children are looked at for one that is, and so many in a walk.
const PEEK_CHILDREN: usize = 32;
const PEEK_BUDGET: usize = 600;

impl ScreenFirst {
    fn new(root: Visit, include_hidden: bool, max_depth: usize) -> ScreenFirst {
        ScreenFirst {
            stack: vec![root],
            later: std::collections::VecDeque::new(),
            second: false,
            seen: HashSet::new(),
            visited: 0,
            cut: false,
            deep: false,
            include_hidden,
            max_depth,
            peeks: PEEK_BUDGET,
        }
    }

    /// Whether a node that is not shown has a child that is, so that what is in it is on the screen although its own box
    /// is not (see [`ScreenFirst`]). Not looked into: a node whose box lies below or right of `window`'s part of the
    /// screen, as what overflows a box goes down and right, nor any once the walk's budget for that is spent.
    async fn peek(&mut self, a11y: &SessionA11y, window: &WindowInfo, visit: &Visit) -> bool {
        if self.peeks == 0 || visit.depth >= self.max_depth {
            return false;
        }
        let rect = a11y.get_extents(&visit.bus, &visit.path).await.and_then(|ext| a11y.map_rect(window, visit.place, ext));
        if let Some([x, y, w, h]) = rect
            && w > 0
            && h > 0
            && (y >= a11y.screen.1 || x >= a11y.screen.0)
        {
            return false;
        }
        let limit = PEEK_CHILDREN.min(self.peeks);
        for (bus, path) in a11y.get_children_capped(&visit.bus, &visit.path, limit).await.list {
            self.peeks = self.peeks.saturating_sub(1);
            self.visited += 1;
            let states = a11y.get_states(&bus, &path).await;
            if !states.is_defunct() && Visit::shown(states) {
                return true;
            }
        }
        false
    }

    /// Whether nodes are left that were not looked at.
    fn unfinished(&self) -> bool {
        !self.stack.is_empty() || !self.later.is_empty()
    }

    /// The next node to look at, with its states; `None` once the walk is through.
    async fn next(&mut self, a11y: &SessionA11y, window: &WindowInfo) -> Option<(Visit, StateSet)> {
        loop {
            let visit = match self.stack.pop() {
                Some(visit) => visit,
                None => {
                    // What was not shown, in document order.
                    self.second = true;
                    self.later.pop_front()?
                }
            };
            if visit.rest {
                self.push_children(a11y, &visit, None).await;
                continue;
            }
            let states = match visit.states {
                Some(states) => states,
                None => {
                    if !self.seen.insert((visit.bus.clone(), visit.path.clone())) {
                        continue;
                    }
                    self.visited += 1;
                    a11y.get_states(&visit.bus, &visit.path).await
                }
            };
            if states.is_defunct() || (!self.include_hidden && visit.depth > 0 && !states.is_visible()) {
                continue;
            }
            if !self.second && visit.depth > 0 && !Visit::shown(states) && !self.peek(a11y, window, &visit).await {
                self.later.push_back(Visit { states: Some(states), ..visit });
                continue;
            }
            return Some((visit, states));
        }
    }

    /// Goes on below `visit`, a node whose own coordinates map by `place` and whose name is `name`; of a large node,
    /// first those children of it that are on the screen of `window`.
    async fn descend(&mut self, a11y: &SessionA11y, window: &WindowInfo, visit: &Visit, place: Placement, name: &str) {
        if visit.depth >= self.max_depth {
            let count = (AtspiNode { a11y, bus: &visit.bus, path: &visit.path }).child_count().await;
            self.deep |= !matches!(count, Ok(Some(0)));
            return;
        }
        let parent_name = Some(name).filter(|n| !n.is_empty()).map(String::from).or_else(|| visit.parent_name.clone());
        let visit = Visit { place, parent_name, ..visit.clone() };
        self.push_children(a11y, &visit, (!self.second).then_some(window)).await;
    }

    /// Puts the children of `visit` on the stack, in document order: with `window`, those of a large node that are on
    /// its screen (and the rest of them for later), else the first that are read of any node.
    async fn push_children(&mut self, a11y: &SessionA11y, visit: &Visit, window: Option<&WindowInfo>) {
        let limit = MAX_CHILDREN_PER_NODE;
        let mut on_screen = None;
        if let Some(window) = window
            && let Ok(Some(count)) = (AtspiNode { a11y, bus: &visit.bus, path: &visit.path }).child_count().await
            && count as usize > limit
        {
            on_screen = a11y.children_on_screen(window, visit.place, &visit.bus, &visit.path, count, limit).await;
        }
        let (first, list) = match on_screen {
            Some((first, list)) => {
                self.cut = true;
                self.later.push_back(Visit { rest: true, ..visit.clone() });
                (first, list)
            }
            None => {
                let children = a11y.get_children_capped(&visit.bus, &visit.path, limit).await;
                self.cut |= children.more || children.unclear;
                (0, children.list)
            }
        };
        for (index, (bus, path)) in list.into_iter().enumerate().rev() {
            let mut order = visit.order.clone();
            order.push((first + index) as u32);
            self.stack.push(Visit {
                bus,
                path,
                depth: visit.depth + 1,
                place: visit.place,
                order,
                parent_name: visit.parent_name.clone(),
                states: None,
                rest: false,
            });
        }
    }
}

struct WalkState {
    visited: usize,
    emitted: usize,
    response_bytes: usize,
    truncated: bool,
    doc_url: Option<String>,
}

impl WalkState {
    fn over_budget(&self, a11y: &SessionA11y, max_elements: usize) -> bool {
        self.emitted >= max_elements
            || self.visited >= MAX_VISITED
            || self.response_bytes >= MAX_RESPONSE_BYTES
            || a11y.is_expired()
    }
}

/// Lists accessibility elements of the focused (or specified) window in the session.
pub fn elements(session: &str, params: &Value) -> Reply {
    let opts = ElementsOpts::from_params(params);
    zbus::block_on(async {
        let mut a11y = SessionA11y::connect(session, false).await?;
        let window = a11y.target_window(opts.window_id)?;
        // The page's text may show a secret typed into it (see `Guard`), before and after the walk.
        check_pages_gone(&mut a11y, session, &window).await?;
        let Some((fbus, fpath, frame_origin)) = a11y.frame_for_window(&window).await? else {
            return Ok(json!({
                "success": true,
                "window": window.summary(),
                "a11y": false,
                "count": 0,
                "truncated": false,
                "elements": [],
                "note": "this window exposes no AT-SPI accessibility tree",
            }));
        };
        let (fbus, fpath) = if opts.document {
            let mut visited = 0usize;
            let mut seen = HashSet::new();
            match find_top_document(&a11y, &fbus, &fpath, 0, &mut visited, &mut seen).await {
                Scan::Found(document) => document,
                Scan::Absent => return Err(Failure::new("not_found", "this window shows no web page (document: true)")),
                Scan::Unknown => {
                    return Err(Failure::new("a11y_unavailable", "could not find the web page in the accessibility tree in time"));
                }
            }
        } else {
            (fbus, fpath)
        };
        let mut walk = WalkState {
            visited: 0,
            emitted: 0,
            response_bytes: 0,
            truncated: false,
            doc_url: None,
        };
        let items = if opts.tree {
            walk_tree(&a11y, &window, frame_origin, &fbus, &fpath, &opts, &mut walk).await
        } else {
            walk_flat(&a11y, &window, frame_origin, &fbus, &fpath, &opts, &mut walk).await
        };
        let mut reply = json!({
            "success": true,
            "window": window.summary(),
            "a11y": true,
            "count": walk.emitted,
            "truncated": walk.truncated,
            "elements": items,
        });
        if let Some(url) = walk.doc_url {
            reply["url"] = json!(url);
        }
        a11y.deadline = Instant::now() + VERIFY_DEADLINE;
        check_pages_gone(&mut a11y, session, &window).await?;
        // Their pages were gone before and after the walk.
        let serials: Vec<u64> = a11y.guards_of(&window).iter().map(|g| g.serial).collect();
        if !serials.is_empty() {
            to_session(session, json!({ "action": "secret_guard_lift", "serials": serials }))?;
        }
        Ok(reply)
    })
}

/// Whether a node of a search for `role` is worth reading in full (about ten calls): one of another role is not, unless
/// it is a document, whose place counts for what is in it; only its role is read for that. `None`: it is gone.
async fn worth_reading(a11y: &SessionA11y, visit: &Visit, role: Option<&str>) -> Option<bool> {
    let Some(wanted) = role else { return Some(true) };
    let role = a11y.get_role_name(&visit.bus, &visit.path).await?;
    Some(role.to_ascii_lowercase().contains(wanted) || is_document_role(&role))
}

/// The elements of a window as a flat list: what is on the screen first, then the rest, each in document order (see
/// [`ScreenFirst`]), as far as the bounds of `opts` and `walk` go.
async fn walk_flat(
    a11y: &SessionA11y,
    window: &WindowInfo,
    place: Placement,
    bus: &str,
    path: &str,
    opts: &ElementsOpts,
    walk: &mut WalkState,
) -> Vec<Value> {
    if let Some(items) = flat_of_role(a11y, window, place, (bus, path), opts, walk).await {
        return items;
    }
    let mut walker = ScreenFirst::new(Visit::root(bus, path, place), opts.include_hidden, opts.max_depth);
    let mut out: Vec<(bool, Vec<u32>, Value)> = Vec::new();
    loop {
        if walk.over_budget(a11y, opts.max_elements) {
            walk.truncated |= walker.unfinished();
            break;
        }
        let Some((visit, states)) = walker.next(a11y, window).await else { break };
        walk.visited = walker.visited;
        match worth_reading(a11y, &visit, opts.role.as_deref()).await {
            None => continue,
            Some(false) => {
                walker.descend(a11y, window, &visit, visit.place, "").await;
                continue;
            }
            Some(true) => {}
        }
        let Some(node) = read_node(a11y, window, visit.place, &visit.bus, &visit.path, opts.max_text).await else {
            continue;
        };
        if walk.doc_url.is_none()
            && is_document_role(&node.role)
            && let Some(url) = &node.url
        {
            walk.doc_url = Some(url.clone());
        }
        let redundant_static = !opts.has_filter()
            && node.role == "static"
            && visit.parent_name.as_deref().is_some_and(|p| !p.is_empty() && p == node.name)
            && !node.states.is_focused();
        let should_emit = if opts.has_filter() {
            node.matches(opts.role.as_deref(), opts.name.as_deref(), opts.interactive)
        } else {
            !node.is_empty_structural() && !redundant_static
        };
        if should_emit {
            let item = node.to_json(Some(visit.depth));
            let item_bytes = serde_json::to_string(&item).map_or(0, |s| s.len() + 1);
            if walk.emitted > 0 && walk.response_bytes + item_bytes > MAX_RESPONSE_BYTES {
                walk.truncated = true;
                break;
            }
            walk.response_bytes += item_bytes;
            out.push((!Visit::shown(states), visit.order.clone(), item));
            walk.emitted += 1;
        }
        walker.descend(a11y, window, &visit, node.place, &node.name).await;
    }
    walk.truncated |= walker.cut;
    out.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    out.into_iter().map(|(_, _, item)| item).collect()
}

/// [`walk_flat`] with a role, in a browser: of all elements of the role (see [`role_matches`]), on the screen first, then
/// the rest, each in page order, as a walk lists them; `None` where it walks. Cut short only by `max_elements` or the
/// size of the reply.
async fn flat_of_role(
    a11y: &SessionA11y,
    window: &WindowInfo,
    place: Placement,
    root: (&str, &str),
    opts: &ElementsOpts,
    walk: &mut WalkState,
) -> Option<Vec<Value>> {
    let role = opts.role.as_deref()?;
    let query = RoleQuery { role, name: opts.name.as_deref(), include_hidden: opts.include_hidden, max_text: opts.max_text };
    let found = role_matches(a11y, window, place, root, query).await?;
    let mut found: Vec<_> = found.into_iter().filter(|(_, _, node)| !opts.interactive || node.is_interactive()).collect();
    found.sort_by_key(|(hidden, order, _)| (*hidden, *order));
    let mut items = Vec::new();
    for (_, _, node) in found {
        if walk.over_budget(a11y, opts.max_elements) {
            walk.truncated = true;
            break;
        }
        let (place, depth, document) = placement_below(a11y, root, place, &node.bus, &node.path).await;
        // A walk goes no deeper.
        if depth > opts.max_depth {
            continue;
        }
        if walk.doc_url.is_none()
            && let Some((dbus, dpath)) = &document
        {
            walk.doc_url = a11y.get_document_url(dbus, dpath).await;
        }
        let node = read_node(a11y, window, place, &node.bus, &node.path, opts.max_text).await.unwrap_or(node);
        let item = node.to_json(Some(depth));
        let item_bytes = serde_json::to_string(&item).map_or(0, |s| s.len() + 1);
        if walk.emitted > 0 && walk.response_bytes + item_bytes > MAX_RESPONSE_BYTES {
            walk.truncated = true;
            break;
        }
        walk.response_bytes += item_bytes;
        walk.emitted += 1;
        items.push(item);
    }
    if walk.doc_url.is_none() {
        let (mut visited, mut seen) = (0usize, HashSet::new());
        if let Scan::Found((dbus, dpath)) = find_top_document(a11y, root.0, root.1, 0, &mut visited, &mut seen).await {
            walk.doc_url = a11y.get_document_url(&dbus, &dpath).await;
        }
    }
    Some(items)
}

/// The elements of a window as a tree: each under the nearest of them it is in, unnamed wrappers left out; what is on
/// the screen is read first (see [`ScreenFirst`]), and the tree is in document order.
async fn walk_tree(
    a11y: &SessionA11y,
    window: &WindowInfo,
    place: Placement,
    bus: &str,
    path: &str,
    opts: &ElementsOpts,
    walk: &mut WalkState,
) -> Vec<Value> {
    let mut walker = ScreenFirst::new(Visit::root(bus, path, place), opts.include_hidden, opts.max_depth);
    let mut found: Vec<(Vec<u32>, Value)> = Vec::new();
    loop {
        if walk.over_budget(a11y, opts.max_elements) {
            walk.truncated |= walker.unfinished();
            break;
        }
        let Some((visit, _)) = walker.next(a11y, window).await else { break };
        walk.visited = walker.visited;
        match worth_reading(a11y, &visit, opts.role.as_deref()).await {
            None => continue,
            Some(false) => {
                walker.descend(a11y, window, &visit, visit.place, "").await;
                continue;
            }
            Some(true) => {}
        }
        let Some(node) = read_node(a11y, window, visit.place, &visit.bus, &visit.path, opts.max_text).await else {
            continue;
        };
        if walk.doc_url.is_none()
            && is_document_role(&node.role)
            && let Some(url) = &node.url
        {
            walk.doc_url = Some(url.clone());
        }
        let self_matches = if opts.has_filter() {
            node.matches(opts.role.as_deref(), opts.name.as_deref(), opts.interactive)
        } else {
            !node.is_empty_structural()
        };
        if self_matches {
            let item = node.to_json(None);
            let item_bytes = serde_json::to_string(&item).map_or(0, |s| s.len() + 1);
            if walk.emitted > 0 && walk.response_bytes + item_bytes > MAX_RESPONSE_BYTES {
                walk.truncated = true;
                break;
            }
            walk.response_bytes += item_bytes;
            walk.emitted += 1;
            found.push((visit.order.clone(), item));
        }
        walker.descend(a11y, window, &visit, node.place, &node.name).await;
    }
    walk.truncated |= walker.cut;
    nest(found)
}

/// Puts elements under the nearest of them they are in, by their place in document order (that of an ancestor begins
/// theirs), in document order.
fn nest(mut items: Vec<(Vec<u32>, Value)>) -> Vec<Value> {
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let mut roots = Vec::new();
    let mut open: Vec<(Vec<u32>, Value)> = Vec::new();
    let close = |open: &mut Vec<(Vec<u32>, Value)>, roots: &mut Vec<Value>| {
        let Some((_, item)) = open.pop() else { return };
        match open.last_mut() {
            Some((_, parent)) => match parent["children"].as_array_mut() {
                Some(children) => children.push(item),
                None => parent["children"] = json!([item]),
            },
            None => roots.push(item),
        }
    };
    for (order, item) in items {
        while open.last().is_some_and(|(above, _)| !order.starts_with(above)) {
            close(&mut open, &mut roots);
        }
        open.push((order, item));
    }
    while !open.is_empty() {
        close(&mut open, &mut roots);
    }
    roots
}

#[derive(Clone, Copy)]
enum Prefer {
    Interactive,
    Editable,
    /// What has a value of its own: a field, a list to choose from, a slider; not the label next to it.
    Value,
    /// A list to choose an option from.
    Choice,
}

/// Resolves a target element by `id` OR by `role`/`name` (with optional `index` and `window`).
async fn resolve_element(
    a11y: &mut SessionA11y,
    params: &Value,
    prefer: Prefer,
    access: Access,
) -> Result<(WindowInfo, NodeData), Failure> {
    if let Some(id) = params["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let Some((bus, path)) = decode_id(id) else {
            return Err(Failure::new("invalid_params", format!("invalid element id {id:?}")));
        };
        let (window, frame_origin) = a11y.window_for_node(&bus, &path, params["window"].as_u64(), params).await?;
        a11y.check_pin(params, &window, access)?;
        let Some(node) = read_node(a11y, &window, frame_origin, &bus, &path, DEFAULT_MAX_TEXT).await else {
            return Err(Failure::new("not_found", format!("element {id:?} no longer exists")));
        };
        return Ok((window, node));
    }

    let role = params["role"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let name = params["name"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    if role.is_none() && name.is_none() {
        return Err(Failure::from("give id, or role and/or name to identify an element"));
    }
    let index = params["index"].as_u64().unwrap_or(0) as usize;
    let window = a11y.action_window(params, access)?;
    let Some((fbus, fpath, frame_origin)) = a11y.frame_of(&window, params).await? else {
        return Err(Failure::new("not_found", "target window exposes no accessibility tree"));
    };
    let (fbus, fpath) = a11y.search_root(params, (fbus, fpath)).await?;

    let search = Search {
        role: role.as_deref(),
        name: name.as_deref(),
        prefer,
        include_hidden: params["include_hidden"] == true,
        wanted: index + 1,
    };
    // Elements suited to the action (editable for set_text, interactive for click/focus) and exact name matches first.
    let matches = find_matching(a11y, &window, frame_origin, &fbus, &fpath, &search).await;
    if let Some(node) = matches.into_iter().nth(index) {
        Ok((window, node))
    } else {
        Err(Failure::new(
            "not_found",
            format!(
                "no matching element found (role={:?}, name={:?}, index={index})",
                role.as_deref().unwrap_or("*"),
                name.as_deref().unwrap_or("*")
            ),
        ))
    }
}

/// What [`find_matching`] looks for.
struct Search<'a> {
    role: Option<&'a str>,
    name: Option<&'a str>,
    prefer: Prefer,
    /// Also elements that are not shown (the options of a closed list).
    include_hidden: bool,
    /// How many of the best matches are asked for (`index` + 1).
    wanted: usize,
}

impl Search<'_> {
    /// How well a node that matches suits: (to the action, by name), 0 best.
    fn rank(&self, node: &NodeData) -> (u8, u8) {
        let kind = match self.prefer {
            Prefer::Editable => !(node.states.is_editable() || node.interfaces.iter().any(|i| i == IFACE_EDITABLE_TEXT)),
            Prefer::Interactive => !node.is_interactive(),
            Prefer::Value => !node.has_value(),
            Prefer::Choice => !is_choice_role(&node.role),
        };
        let name = match self.name {
            Some(nf) if node.name.to_ascii_lowercase() == nf => 0,
            Some(nf) if node.name.to_ascii_lowercase().contains(nf) => 1,
            _ => 2,
        };
        (u8::from(kind), name)
    }
}

/// AT-SPI's roles by their numbers (`AtspiRole` of at-spi2-core 2.62, in its order), with the names apps give them
/// (`GetRoleName`): at-spi's, and ATK's where they differ, which at-spi2-atk gives (GTK 3, Chromium, Firefox).
const ROLE_NAMES: [&[&str]; 131] = [
    &["invalid"], &["accelerator label"], &["alert"], &["animation"], &["arrow"], &["calendar"], &["canvas"],
    &["check box"], &["check menu item"], &["color chooser"], &["column header"], &["combo box"],
    &["date editor", "dateeditor"], &["desktop icon"], &["desktop frame"], &["dial"], &["dialog"],
    &["directory pane"], &["drawing area"], &["file chooser"], &["filler"], &["focus traversable"],
    &["font chooser", "fontchooser"], &["frame"], &["glass pane"], &["html container"], &["icon"], &["image"],
    &["internal frame"], &["label"], &["layered pane"], &["list"], &["list item"], &["menu"], &["menu bar"],
    &["menu item"], &["option pane"], &["page tab"], &["page tab list"], &["panel"], &["password text"],
    &["popup menu"], &["progress bar"], &["button", "push button"], &["radio button"], &["radio menu item"],
    &["root pane"], &["row header"], &["scroll bar"], &["scroll pane"], &["separator"], &["slider"], &["spin button"],
    &["split pane"], &["status bar", "statusbar"], &["table"], &["table cell"], &["table column header"],
    &["table row header"], &["tearoff menu item", "tear off menu item"], &["terminal"], &["text"], &["toggle button"],
    &["tool bar"], &["tool tip"], &["tree"], &["tree table"], &["unknown"], &["viewport"], &["window"], &["extended"],
    &["header"], &["footer"], &["paragraph"], &["ruler"], &["application"], &["autocomplete"],
    &["editbar", "edit bar"], &["embedded", "embedded component"], &["entry"], &["chart"], &["caption"],
    &["document frame"], &["heading"], &["page"], &["section"], &["redundant object"], &["form"], &["link"],
    &["input method window"], &["table row"], &["tree item"], &["document spreadsheet"], &["document presentation"],
    &["document text"], &["document web"], &["document email"], &["comment"], &["list box"], &["grouping"],
    &["image map"], &["notification"], &["info bar"], &["level bar"], &["title bar"], &["block quote"], &["audio"],
    &["video"], &["definition"], &["article"], &["landmark"], &["log"], &["marquee"], &["math"], &["rating"],
    &["timer"], &["static"], &["math fraction"], &["math root"], &["subscript"], &["superscript"],
    &["description list"], &["description term"], &["description value"], &["footnote"], &["content deletion"],
    &["content insertion"], &["mark"], &["suggestion"], &["push button menu"], &["switch"],
];

/// 32-bit words of a set of roles.
const ROLE_WORDS: usize = ROLE_NAMES.len().div_ceil(32);

/// The roles whose names contain `filter` (in lower case, as [`NodeData::matches`] compares them), as the bit set of a
/// `Collection` match rule; `None` where no name does.
fn role_bits(filter: &str) -> Option<[i32; ROLE_WORDS]> {
    let mut bits = [0i32; ROLE_WORDS];
    let mut any = false;
    for (number, names) in ROLE_NAMES.iter().enumerate() {
        if names.iter().any(|name| name.contains(filter)) {
            bits[number / 32] |= 1 << (number % 32);
            any = true;
        }
    }
    any.then_some(bits)
}

/// At most so many nodes of a role are asked of an app at once: its reply is a bus name and a path for each.
const ROLE_NODES: i32 = 500;

/// The nodes below `root` with a role whose name contains `filter`, in document order, asked of the app in one call
/// (`Collection.GetMatches`) instead of walking its tree: the 29 headings of a long article in ~15 ms, where a walk
/// looked at its 2000 nodes for 0.5 s. `None` where that does not tell all of them: an app without `Collection` (Qt),
/// no answer in time, as many as [`ROLE_NODES`] or more, or a root with such a role itself (a walk counts it).
async fn nodes_of_role(a11y: &SessionA11y, root: (&str, &str), filter: &str) -> Option<Vec<(String, String)>> {
    let roles = role_bits(filter)?;
    let (bus, path) = root;
    if a11y.get_role_name(bus, path).await?.to_ascii_lowercase().contains(filter) {
        return None;
    }
    // States, attributes and interfaces: all of none (anything); roles: any of them; not inverted; in document order.
    const ALL: i32 = 1;
    const ANY: i32 = 2;
    const CANONICAL: u32 = 1;
    type Rule = (Vec<i32>, i32, HashMap<String, String>, i32, Vec<i32>, i32, Vec<String>, i32, bool);
    let rule: Rule = (vec![0, 0], ALL, HashMap::new(), ALL, roles.to_vec(), ANY, Vec::new(), ALL, false);
    let found: Vec<(String, OwnedObjectPath)> =
        a11y.call(bus, path, IFACE_COLLECTION, "GetMatches", &(rule, CANONICAL, ROLE_NODES, true)).await?;
    if found.len() >= ROLE_NODES as usize {
        return None;
    }
    let found = found.into_iter().filter(|(_, path)| path.as_str() != ATSPI_NULL_PATH);
    Some(found.map(|(b, p)| (if b.is_empty() { bus.to_string() } else { b }, p.to_string())).collect())
}

/// Whether a node of `role` may match a search for `name`: its name, description or text (as [`read_node`] reads them)
/// contains it. Read one after the other, so that a node of another name costs a few calls instead of a full read
/// (about ten); never the text of a password field.
async fn may_be_named(a11y: &SessionA11y, bus: &str, path: &str, role: &str, name: &str, max_text: usize) -> bool {
    let contains = |s: &str| s.to_ascii_lowercase().contains(name);
    a11y.get_name(bus, path).await.is_some_and(|n| contains(&n))
        || a11y.get_description(bus, path).await.is_some_and(|d| contains(d.trim()))
        || (role != "password text"
            && a11y.get_interfaces(bus, path).await.iter().any(|i| i == IFACE_TEXT)
            && a11y.get_text(bus, path, max_text).await.is_some_and(|t| contains(&t)))
}

/// Whether a node a search by `name` alone (no role) visits is worth reading in full: it may have the name (see
/// [`may_be_named`]), or it is a document, whose place counts for what is in it. `None`: it is gone.
async fn worth_reading_named(a11y: &SessionA11y, visit: &Visit, name: &str) -> Option<bool> {
    let role = a11y.get_role_name(&visit.bus, &visit.path).await?;
    Some(is_document_role(&role) || may_be_named(a11y, &visit.bus, &visit.path, &role, name, DEFAULT_MAX_TEXT).await)
}

/// Where a node found without a walk is placed (see [`Placement`]): by the outermost document between it and `root`, the
/// root included, as a walk from the root places it; with how deep below the root it is, and that document.
async fn placement_below(
    a11y: &SessionA11y,
    root: (&str, &str),
    place: Placement,
    bus: &str,
    path: &str,
) -> (Placement, usize, Option<(String, String)>) {
    let mut at = (bus.to_string(), path.to_string());
    let mut outermost = None;
    let mut depth = 0;
    for _ in 0..MAX_DEPTH_LIMIT {
        if a11y.get_role_name(&at.0, &at.1).await.is_some_and(|role| is_document_role(&role)) {
            outermost = Some(at.clone());
        }
        if (at.0.as_str(), at.1.as_str()) == root {
            break;
        }
        match a11y.get_parent(&at.0, &at.1).await {
            Some(parent) => at = parent,
            None => break,
        }
        depth += 1;
    }
    let place = match &outermost {
        Some((dbus, dpath)) => a11y.document_placement(place, dbus, dpath).await,
        None => place,
    };
    (place, depth, outermost)
}

/// The nodes a search with a role finds in a browser's window, each as `(not shown, document order, node)`, without
/// walking its tree (see [`nodes_of_role`]); `None` where it has to walk. Only in browsers: there a part of a page that
/// is not shown is not in the tree at all, while a GTK widget inside a hidden one may still say it is visible, which
/// only a walk (that does not go into what is not visible) gets right. Their places are those of the root, see
/// [`placed`].
async fn role_matches(
    a11y: &SessionA11y,
    window: &WindowInfo,
    place: Placement,
    root: (&str, &str),
    query: RoleQuery<'_>,
) -> Option<Vec<(bool, u32, NodeData)>> {
    let RoleQuery { role, name, include_hidden, max_text } = query;
    if !crate::domain::is_browser_app_id(window.app_id.as_deref()) {
        return None;
    }
    let nodes = nodes_of_role(a11y, root, role).await?;
    let mut found = Vec::new();
    for (order, (bus, path)) in nodes.into_iter().enumerate() {
        if a11y.is_expired() {
            return None;
        }
        if let Some(name) = name {
            let Some(actual) = a11y.get_role_name(&bus, &path).await else { continue };
            if !may_be_named(a11y, &bus, &path, &actual, name, max_text).await {
                continue;
            }
        }
        let states = a11y.get_states(&bus, &path).await;
        if states.is_defunct() || (!include_hidden && !states.is_visible()) {
            continue;
        }
        let Some(node) = read_node(a11y, window, place, &bus, &path, max_text).await else { continue };
        if node.matches(Some(role), name, false) {
            found.push((!Visit::shown(states), order as u32, node));
        }
    }
    Some(found)
}

/// What [`role_matches`] looks for: a role, maybe a name, also what is not visible, and text read up to so many
/// characters.
#[derive(Clone, Copy)]
struct RoleQuery<'a> {
    role: &'a str,
    name: Option<&'a str>,
    include_hidden: bool,
    max_text: usize,
}

/// A node of [`role_matches`] read again with its place.
async fn placed(a11y: &SessionA11y, window: &WindowInfo, place: Placement, root: (&str, &str), node: NodeData) -> NodeData {
    let (place, _, _) = placement_below(a11y, root, place, &node.bus, &node.path).await;
    read_node(a11y, window, place, &node.bus, &node.path, DEFAULT_MAX_TEXT).await.unwrap_or(node)
}

/// [`find_matching`] with a role, in a browser: of all nodes of the role, without walking the tree (see
/// [`role_matches`]); `None` where the tree has to be walked.
async fn matching_of_role(
    a11y: &SessionA11y,
    window: &WindowInfo,
    place: Placement,
    root: (&str, &str),
    search: &Search<'_>,
) -> Option<Vec<NodeData>> {
    let role = search.role?;
    let query = RoleQuery { role, name: search.name, include_hidden: search.include_hidden, max_text: DEFAULT_MAX_TEXT };
    let found = role_matches(a11y, window, place, root, query).await?;
    let mut ranked: Vec<_> = found
        .into_iter()
        .map(|(hidden, order, node)| ((search.rank(&node), hidden, order), node))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    let mut out = Vec::new();
    for (i, (_, node)) in ranked.into_iter().enumerate() {
        out.push(if i < search.wanted { placed(a11y, window, place, root, node).await } else { node });
    }
    Some(out)
}

/// The elements that match `search`, at most 100, best first: suited to the action, then by name (exact before
/// contains), then on the screen before not, then in document order. What is on the screen is looked at first (see
/// [`ScreenFirst`]), so it is found also where the tree is too large to be read in full. Once as many as are asked for
/// (`search.wanted`) have the best rank there is (suited, exactly named if a name is asked for, on the screen), nothing
/// left can come before them, and the walk ends: round 7's click on Wikipedia's "External links" went on through the
/// 1380 nodes off the screen up to the walk's bounds after it had found the link on the screen (1.4–1.6 s, now 0.1–0.3).
async fn find_matching(
    a11y: &SessionA11y,
    window: &WindowInfo,
    place: Placement,
    bus: &str,
    path: &str,
    search: &Search<'_>,
) -> Vec<NodeData> {
    if let Some(found) = matching_of_role(a11y, window, place, (bus, path), search).await {
        return found;
    }
    let mut walker = ScreenFirst::new(Visit::root(bus, path, place), search.include_hidden, MAX_DEPTH_LIMIT);
    // (Suited to the action, by name, not on the screen), place in document order.
    type Rank = ((u8, u8, bool), Vec<u32>);
    let mut matches: Vec<(Rank, NodeData)> = Vec::new();
    // Without a name to match, every match ranks the same by name.
    let best = (0u8, if search.name.is_some() { 0u8 } else { 2 }, false);
    while walker.visited < MAX_VISITED && matches.len() < 100 && !a11y.is_expired() {
        if matches.iter().filter(|((rank, _), _)| *rank == best).count() >= search.wanted {
            break;
        }
        let Some((visit, states)) = walker.next(a11y, window).await else { break };
        let worth = match (search.role, search.name) {
            (None, Some(name)) => worth_reading_named(a11y, &visit, name).await,
            _ => worth_reading(a11y, &visit, search.role).await,
        };
        match worth {
            None => continue,
            Some(false) => {
                walker.descend(a11y, window, &visit, visit.place, "").await;
                continue;
            }
            Some(true) => {}
        }
        let Some(node) = read_node(a11y, window, visit.place, &visit.bus, &visit.path, DEFAULT_MAX_TEXT).await else {
            continue;
        };
        if node.matches(search.role, search.name, false) {
            let (kind_rank, name_rank) = search.rank(&node);
            walker.descend(a11y, window, &visit, node.place, &node.name).await;
            matches.push((((kind_rank, name_rank, !Visit::shown(states)), visit.order), node));
            continue;
        }
        walker.descend(a11y, window, &visit, node.place, &node.name).await;
    }
    matches.sort_by(|a, b| a.0.cmp(&b.0));
    matches.into_iter().map(|(_, node)| node).collect()
}

/// Input an AT-SPI action falls back to (a click at the element): in a pinned batch only into the element's window,
/// which has the focus (see [`Pinned`]).
fn pinned_input(params: &Value, window: &WindowInfo, mut request: Value) -> Value {
    if Pinned::from_params(params).is_some() {
        request["target_window"] = json!(window.id);
    }
    request
}

fn pick_click_action(role: &str, actions: &[String]) -> Option<i32> {
    if actions.is_empty() {
        return None;
    }
    const PREFERRED: &[&str] = &["click", "press", "activate", "toggle", "jump", "open", "select"];
    for wanted in PREFERRED {
        if let Some(i) = actions.iter().position(|a| a.eq_ignore_ascii_case(wanted)) {
            return Some(i as i32);
        }
    }
    // Chromium exposes unnamed default action ("") at index 0 for interactive elements.
    if is_interactive_role(role) { Some(0) } else { None }
}

fn center_on_screen(rect: Option<[i32; 4]>, screen: (i32, i32)) -> Option<[i32; 2]> {
    let [x, y, w, h] = rect?;
    if w <= 0 || h <= 0 {
        return None;
    }
    let cx = x.saturating_add(w / 2);
    let cy = y.saturating_add(h / 2);
    ((0..screen.0).contains(&cx) && (0..screen.1).contains(&cy)).then_some([cx, cy])
}

/// How long a focus asked for may take to show in the tree (a browser's renderer answers through its browser process).
const FOCUS_CONFIRM: Duration = Duration::from_millis(1000);
const FOCUS_POLL: Duration = Duration::from_millis(15);

/// Whether `states` say an element can be used: enabled or sensitive.
fn usable(states: StateSet) -> bool {
    states.has(STATE_ENABLED) || states.has(STATE_SENSITIVE)
}

/// Whether an element is disabled (`<input disabled>`, an insensitive GTK entry, a `<fieldset disabled>` around it):
/// it is neither enabled nor sensitive, where one of its ancestors says it is, so the toolkit tells those states at all.
/// Not one that is read-only, which Chromium does not call enabled either, but which takes the focus.
async fn is_disabled(a11y: &SessionA11y, node: &NodeData) -> bool {
    if usable(node.states) || node.states.has(STATE_READ_ONLY) {
        return false;
    }
    let (mut bus, mut path) = (node.bus.clone(), node.path.clone());
    for _ in 0..MAX_DEPTH_LIMIT {
        let Some((pbus, ppath)) = a11y.get_parent(&bus, &path).await else { return false };
        if ppath == REGISTRY_ROOT || a11y.is_expired() {
            return false;
        }
        if usable(a11y.get_states(&pbus, &ppath).await) {
            return true;
        }
        (bus, path) = (pbus, ppath);
    }
    false
}

/// Refuses an element that is disabled with the code `disabled`: acting on it would do nothing, and keys meant for it
/// would go to whatever still has the focus (round 6: `set_text` on a disabled field replaced the text of the field
/// before it).
async fn refuse_disabled(a11y: &SessionA11y, window: &WindowInfo, node: &NodeData, what: &str) -> Result<(), Failure> {
    if !is_disabled(a11y, node).await {
        return Ok(());
    }
    let element = if a11y.guards_of(window).is_empty() && !node.name.is_empty() {
        format!("the {} {:?}", node.role, node.name)
    } else {
        format!("the {}", node.role)
    };
    Err(Failure::new("disabled", format!("{element} is disabled; {what}")))
}

/// Whether the element, or one of what it holds (GTK 4's entry has its text inside), has the keyboard focus now.
async fn holds_focus(a11y: &SessionA11y, node: &NodeData) -> bool {
    if a11y.get_states(&node.bus, &node.path).await.is_focused() {
        return true;
    }
    // A few levels and nodes: a compound control, not a whole page.
    let mut level = vec![(node.bus.clone(), node.path.clone())];
    let mut looked = 0usize;
    for _ in 0..3 {
        let mut next = Vec::new();
        for (bus, path) in &level {
            for (cbus, cpath) in a11y.get_children_capped(bus, path, 16).await.list {
                looked += 1;
                if looked > 48 || a11y.is_expired() {
                    return false;
                }
                if a11y.get_states(&cbus, &cpath).await.is_focused() {
                    return true;
                }
                next.push((cbus, cpath));
            }
        }
        level = next;
    }
    false
}

/// Moves the keyboard focus to `node` (AT-SPI `GrabFocus`, else a click at its middle) and waits until the tree shows
/// it there. Nothing that types may follow without that: keys would go to whatever has the focus instead (a field
/// before it). Fails with `disabled`, `not_focusable` (it cannot take the focus) or `focus_unconfirmed`, after which
/// no key was sent; `what` says what was not done. Gives how the focus was moved.
async fn focus_confirmed(
    a11y: &mut SessionA11y,
    session: &str,
    params: &Value,
    window: &WindowInfo,
    node: &NodeData,
    what: &str,
) -> Result<&'static str, Failure> {
    refuse_disabled(a11y, window, node, what).await?;
    if holds_focus(a11y, node).await {
        return Ok("none");
    }
    let grabbed = node.interfaces.iter().any(|i| i == IFACE_COMPONENT)
        && a11y.grab_focus(&node.bus, &node.path).await.unwrap_or(false);
    let method = if grabbed {
        "grab_focus"
    } else {
        let Some(coord) = center_on_screen(node.rect, a11y.screen) else {
            return Err(Failure::new(
                "not_focusable",
                format!("the {} cannot take the focus through accessibility and is not on the screen to be clicked; {what}", node.role),
            ));
        };
        let click = to_session(session, pinned_input(params, window, json!({ "action": "left_click", "coordinate": coord })))?;
        if click["success"] != true {
            let code = click["code"].as_str().map_or("failed", static_code);
            return Err(Failure::new(code, click["error"].as_str().unwrap_or("the click failed").to_string()));
        }
        "click"
    };
    let until = Instant::now() + FOCUS_CONFIRM;
    a11y.deadline = a11y.deadline.max(until + Duration::from_millis(500));
    loop {
        if holds_focus(a11y, node).await {
            return Ok(method);
        }
        if Instant::now() >= until {
            break;
        }
        std::thread::sleep(FOCUS_POLL);
    }
    let states = a11y.get_states(&node.bus, &node.path).await;
    refuse_disabled(a11y, window, &NodeData { states, ..node.clone() }, what).await?;
    if !states.has(STATE_FOCUSABLE) && !states.is_editable() {
        return Err(Failure::new("not_focusable", format!("the {} did not take the focus (it is not focusable); {what}", node.role)));
    }
    Err(Failure::new(
        "focus_unconfirmed",
        format!("the {} did not show the focus within {} s after {method}; {what}", node.role, FOCUS_CONFIRM.as_secs_f64()),
    ))
}

/// Clicks an element by AT-SPI `DoAction`, falling back to clicking the center of its bounding rectangle.
pub fn click_element(session: &str, params: &Value) -> Reply {
    zbus::block_on(async {
        let mut a11y = SessionA11y::connect(session, true).await?;
        let (window, node) = resolve_element(&mut a11y, params, Prefer::Interactive, Access::Write).await?;
        refuse_disabled(&a11y, &window, &node, "nothing was clicked").await?;
        let tainted = !a11y.guards_of(&window).is_empty();
        let summary = if tainted {
            json!({ "id": node.id, "role": node.role, "rect": node.rect })
        } else {
            json!({ "id": node.id, "role": node.role, "name": node.name, "rect": node.rect })
        };

        if node.interfaces.iter().any(|i| i == IFACE_ACTION)
            && let Some(action_idx) = pick_click_action(&node.role, &node.actions)
            && let Ok(true) = a11y.do_action(&node.bus, &node.path, action_idx).await
        {
            return Ok(json!({ "success": true, "method": "action", "element": summary }));
        }

        let Some(coord) = center_on_screen(node.rect, a11y.screen) else {
            return Err(Failure::new(
                "failed",
                "element has no AT-SPI click action and no on-screen bounding box to click",
            ));
        };
        let click = to_session(session, pinned_input(params, &window, json!({ "action": "left_click", "coordinate": coord })))?;
        if click["success"] != true {
            return Ok(click);
        }
        Ok(json!({ "success": true, "method": "click", "coordinate": coord, "element": summary }))
    })
}

/// Focuses an element via AT-SPI `Component.GrabFocus`, falling back to clicking its center, and succeeds only once the
/// tree shows the focus on it (see [`focus_confirmed`]).
pub fn focus_element(session: &str, params: &Value) -> Reply {
    zbus::block_on(async {
        let mut a11y = SessionA11y::connect(session, true).await?;
        let (window, node) = resolve_element(&mut a11y, params, Prefer::Interactive, Access::Write).await?;
        let summary = summary(&a11y, &window, &node);
        let method = focus_confirmed(&mut a11y, session, params, &window, &node, "the focus was not moved there").await?;
        Ok(json!({ "success": true, "method": method, "element": summary }))
    })
}

/// How long `set_text` waits for the field to show the text, at most (Chromium's renderer takes typed text a while
/// after its browser process), and how long a field that shows something else may stay so before it counts as having
/// taken what it is going to.
const SET_PATIENCE: Duration = Duration::from_secs(2);
const SET_STILL: Duration = Duration::from_millis(300);

thread_local! {
    /// What the field of the last `set_text` has to show, also where it did not: Return right after it checks it (see
    /// `actions::submit_guard`). Taken by `actions::run`.
    pub static SET_EXPECTATION: std::cell::RefCell<Option<FieldExpectation>> = const { std::cell::RefCell::new(None) };
}

/// Waits until the field shows what `set_text` set (see [`shows_expected`]), and says how. `Verified::Unreadable` where
/// its text cannot be read; `text_unconfirmed` where it shows something else (round 6: past `maxlength` or into a page
/// that stops the keys, it said it succeeded, and Return then submitted the field as it was; round 7: `!?!` into a field
/// that stops keys left it empty, which has the same letters and digits). `tainted`: the window may show a secret, so
/// the failure does not say what the field shows.
async fn verify_set(a11y: &mut SessionA11y, expected: &FieldExpectation, tainted: bool) -> Result<Verified, Failure> {
    let (bus, path) = &expected.element;
    let started = Instant::now();
    a11y.deadline = a11y.deadline.max(started + SET_PATIENCE + Duration::from_millis(500));
    let mut last: Option<(String, Instant)> = None;
    let mut own_control = None;
    loop {
        let Some((text, selection)) = field_text(a11y, bus, path).await else { return Ok(Verified::Unreadable) };
        // Whether it is a control of the app's own (a browser's address bar, which completes what it takes) or in a
        // page: asked only where that counts.
        if selection.is_some() && own_control.is_none() && text != expected.value {
            own_control = Some(outside_page(a11y, bus, path).await);
        }
        if let Some(verified) = shows_expected(&text, selection, expected, own_control == Some(true)) {
            return Ok(verified);
        }
        let now = Instant::now();
        let since = match &last {
            Some((before, since)) if *before == text => *since,
            _ => now,
        };
        if now.duration_since(since) >= SET_STILL || now.duration_since(started) >= SET_PATIENCE {
            let formatted = expected.verify == Verify::Formatted;
            return Err(Failure::new(
                "text_unconfirmed",
                format!(
                    "the field did not take the text{}: it has {} characters where the text has {}{} (maxlength, a page \
                     that drops, stops or changes keys); look with elements, {}or pass verify: false for a field that \
                     shows what it takes differently (a date picker)",
                    if formatted { ", not even formatted" } else { " exactly" },
                    text.chars().count(),
                    expected.value.chars().count(),
                    if tainted { String::new() } else { field_shows(&text) },
                    if formatted { "" } else { "verify: \"formatted\" for a field that formats it (a phone number), " },
                ),
            ));
        }
        last = Some((text, since));
        std::thread::sleep(CONFIRM_POLL);
    }
}

/// Whether an element is outside any page (a document): one of an app's own controls.
async fn outside_page(a11y: &SessionA11y, bus: &str, path: &str) -> bool {
    let mut at = (bus.to_string(), path.to_string());
    for _ in 0..MAX_DEPTH_LIMIT {
        if a11y.get_role_name(&at.0, &at.1).await.is_some_and(|role| is_document_role(&role)) {
            return false;
        }
        match a11y.get_parent(&at.0, &at.1).await {
            Some(parent) => at = parent,
            None => return true,
        }
    }
    false
}

/// `set_text`'s reply once the field shows the text, with how that was checked (`verified`, see [`Verified`]).
async fn set_verified(
    a11y: &mut SessionA11y,
    expected: &FieldExpectation,
    tainted: bool,
    mut reply: Value,
) -> Reply {
    let verified = if expected.verify == Verify::Off {
        Verified::Skipped
    } else {
        SET_EXPECTATION.set(Some(expected.clone()));
        verify_set(a11y, expected, tainted).await?
    };
    reply["verified"] = json!(verified.as_str());
    Ok(reply)
}

/// Sets text in an editable field via AT-SPI `EditableText.SetTextContents` (falling back to focus + select-all + type
/// for toolkits like Chromium that do not implement `EditableText`), and checks the field shows it as `verify` says
/// (`verified` in the reply, see [`Verified`]). Refuses password fields so secrets always go through `type` with
/// `from_command`.
pub fn set_text(session: &str, params: &Value) -> Reply {
    let Some(text) = params["text"].as_str() else {
        return Err(Failure::from("set_text needs text"));
    };
    if params.get("from_command").is_some() {
        return Err(Failure::from("set_text does not accept from_command; use focus_element and type with from_command for secrets"));
    }
    let verify = Verify::from_param(&params["verify"]).map_err(|e| Failure::new("invalid_params", e))?;
    zbus::block_on(async {
        let mut a11y = SessionA11y::connect(session, true).await?;
        let (window, node) = resolve_element(&mut a11y, params, Prefer::Editable, Access::Write).await?;
        if node.role == "password text" {
            return Err(Failure::new(
                "invalid_params",
                "refusing set_text on a password field; use focus_element and type with from_command and expect_domain",
            ));
        }
        let has_editable_iface = node.interfaces.iter().any(|i| i == IFACE_EDITABLE_TEXT);
        let is_editable = has_editable_iface
            || node.states.is_editable()
            || (is_editable_role(&node.role) && !node.states.has(STATE_READ_ONLY));
        if !is_editable {
            return Err(Failure::new("not_editable", format!("element ({}) is not an editable text field", node.role)));
        }
        refuse_disabled(&a11y, &window, &node, "nothing was typed").await?;
        // The name is the page's text, which may show a secret typed into it.
        let tainted = !a11y.guards_of(&window).is_empty();
        let summary = if tainted {
            json!({ "id": node.id, "role": node.role, "rect": node.rect })
        } else {
            json!({ "id": node.id, "role": node.role, "name": node.name, "rect": node.rect })
        };

        let expected = FieldExpectation {
            element: (node.bus.clone(), node.path.clone()),
            value: text.to_string(),
            caret: text.chars().count(),
            verify,
            before: None,
        };

        if has_editable_iface && let Ok(true) = a11y.set_text_contents(&node.bus, &node.path, text).await {
            let reply = json!({ "success": true, "method": "editable_text", "element": summary });
            return set_verified(&mut a11y, &expected, tainted, reply).await;
        }

        // Fallback for toolkits without EditableText (such as Chromium web inputs): focus, and only once the tree shows
        // it on the field, select all, clear, and type.
        focus_confirmed(&mut a11y, session, params, &window, &node, "nothing was typed").await?;
        // Only into the element's window: ctrl+a and BackSpace in another one would clear what that shows.
        let select_all = to_session(session, json!({ "action": "key", "text": "ctrl+a", "target_window": window.id }))?;
        if select_all["success"] != true {
            return Ok(select_all);
        }
        let clear = to_session(session, json!({ "action": "key", "text": "BackSpace", "target_window": window.id }))?;
        if clear["success"] != true {
            return Ok(clear);
        }
        if !text.is_empty() {
            let status = to_session(session, json!({ "action": "status" }))?;
            if status["success"] != true {
                return Ok(status);
            }
            if status["focused"]["id"].as_u64() != Some(window.id) {
                return Err(Failure::new("focus_changed", "another window has the focus now; nothing was typed"));
            }
            let focus_serial = status["focus_serial"].as_u64();
            let typed = type_text_exact(session, text, window.id, focus_serial)?;
            if typed["success"] != true {
                return Ok(typed);
            }
        }
        set_verified(&mut a11y, &expected, tainted, json!({ "success": true, "method": "type", "element": summary })).await
    })
}

const WAIT_POLL: Duration = Duration::from_millis(40);
const DEFAULT_WAIT_TIMEOUT_S: f64 = 5.0;

fn parse_wait_timeout(v: &Value) -> Result<f64, Failure> {
    match v {
        Value::Null => Ok(DEFAULT_WAIT_TIMEOUT_S),
        _ => match v.as_f64() {
            Some(s) if s.is_finite() && (0.0..=300.0).contains(&s) => Ok(s),
            _ => Err(Failure::from("timeout must be a number of seconds between 0 and 300")),
        },
    }
}

/// Condition for `wait_for_value`: at least one constraint must be given.
#[derive(Debug, Clone)]
struct ValueCondition {
    equals: Option<String>,
    not_equals: Option<String>,
    contains: Option<String>,
    length: Option<usize>,
    min_length: Option<usize>,
    non_empty: bool,
}

impl ValueCondition {
    fn from_params(params: &Value) -> Result<ValueCondition, Failure> {
        let equals = match &params["equals"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => return Err(Failure::from("equals must be a string")),
        };
        let not_equals = match &params["not_equals"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => return Err(Failure::from("not_equals must be a string")),
        };
        let contains = match &params["contains"] {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => return Err(Failure::from("contains must be a string")),
        };
        let length = match &params["length"] {
            Value::Null => None,
            v => match v.as_u64() {
                Some(n) => Some(n as usize),
                None => return Err(Failure::from("length must be a non-negative integer")),
            },
        };
        let min_length = match &params["min_length"] {
            Value::Null => None,
            v => match v.as_u64() {
                Some(n) => Some(n as usize),
                None => return Err(Failure::from("min_length must be a non-negative integer")),
            },
        };
        let non_empty = match &params["non_empty"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            _ => return Err(Failure::from("non_empty must be a boolean")),
        };
        if equals.is_none()
            && not_equals.is_none()
            && contains.is_none()
            && length.is_none()
            && min_length.is_none()
            && !non_empty
        {
            return Err(Failure::from(
                "wait_for_value needs at least one condition: equals, not_equals, contains, length, min_length or non_empty",
            ));
        }
        Ok(ValueCondition { equals, not_equals, contains, length, min_length, non_empty })
    }

    /// An exact value (`equals`, `length`): what input leads to, not a moment on the way there (see
    /// [`confirm_renderer`]).
    fn is_exact(&self) -> bool {
        self.equals.is_some() || self.length.is_some()
    }

    fn needs_full_text(&self) -> bool {
        self.equals.is_some() || self.not_equals.is_some() || self.contains.is_some()
    }

    fn matches(&self, text: &str, len: usize) -> bool {
        if let Some(eq) = &self.equals
            && text != eq
        {
            return false;
        }
        if let Some(neq) = &self.not_equals
            && text == neq
        {
            return false;
        }
        if let Some(sub) = &self.contains
            && !text.contains(sub.as_str())
        {
            return false;
        }
        if let Some(exact) = self.length
            && len != exact
        {
            return false;
        }
        if let Some(min) = self.min_length
            && len < min
        {
            return false;
        }
        !(self.non_empty && len == 0)
    }
}

fn format_numeric_value(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Reads the full text/value and exact character length of a non-password element for `wait_for_value`.
async fn read_element_value(a11y: &SessionA11y, node: &NodeData, need_full: bool) -> (String, usize) {
    // A list to choose from: the option chosen (a `<select>` has the label as its name, and no text of its own), unless
    // it is a field one can also type into.
    if is_choice_role(&node.role) && !node.states.is_editable() {
        let chosen = chosen_option(a11y, &node.bus, &node.path).await.unwrap_or_default();
        let len = chosen.chars().count();
        return (chosen, len);
    }
    let editable = node.states.is_editable()
        || node.interfaces.iter().any(|i| i == IFACE_EDITABLE_TEXT)
        || is_editable_role(&node.role);
    let has_text = node.interfaces.iter().any(|i| i == IFACE_TEXT);
    if has_text
        && let Some(count) = a11y.get_character_count(&node.bus, &node.path).await
    {
        if count <= 0 {
            if editable {
                return (String::new(), 0);
            }
        } else {
            let max_read = if need_full { MAX_REPLY.min(i32::MAX as usize) as i32 } else { DEFAULT_MAX_TEXT as i32 };
            let end = count.min(max_read);
            if let Some(raw) = a11y.call::<_, String>(&node.bus, &node.path, IFACE_TEXT, "GetText", &(0i32, end)).await {
                let cleaned = raw.replace('\u{fffc}', "");
                let text = if editable { cleaned } else { cleaned.trim().to_string() };
                if editable || !text.is_empty() {
                    let len = if (editable || !raw.contains('\u{fffc}')) && end < count {
                        count as usize
                    } else {
                        text.chars().count()
                    };
                    return (text, len);
                }
            }
        }
    }
    if let Some(val) = &node.value
        && let Some(cur) = val["current"].as_f64()
    {
        let s = format_numeric_value(cur);
        let len = s.chars().count();
        return (s, len);
    }
    // Non-editable containers (e.g. Chromium role="status" with static text children): collect static children text.
    if !editable {
        let children = a11y.get_children_capped(&node.bus, &node.path, 32).await.list;
        let mut combined = String::new();
        for (cbus, cpath) in children {
            if a11y.is_expired() {
                break;
            }
            if let Some(crole) = a11y.get_role_name(&cbus, &cpath).await
                && matches!(crole.as_str(), "static" | "label" | "text")
                && let Some(cname) = a11y.get_name(&cbus, &cpath).await
            {
                combined.push_str(&cname);
            }
        }
        let trimmed = combined.trim().to_string();
        if !trimmed.is_empty() {
            let len = trimmed.chars().count();
            return (trimmed, len);
        }
        let name = node.name.trim().to_string();
        let len = name.chars().count();
        return (name, len);
    }
    (String::new(), 0)
}

/// The name of the option chosen in a list or a combo box: what its `Selection` (or that of the list it has, as a
/// `<select>` has a hidden menu) says is selected, else the first option with the state `selected`.
async fn chosen_option(a11y: &SessionA11y, bus: &str, path: &str) -> Option<String> {
    let mut holders = vec![(bus.to_string(), path.to_string())];
    holders.extend(a11y.get_children_capped(bus, path, 8).await.list);
    for (hbus, hpath) in &holders {
        let count: Option<i32> = a11y.property(hbus, hpath, IFACE_SELECTION, "NSelectedChildren").await;
        if count.is_some_and(|n| n > 0)
            && let Some((cbus, cpath)) = a11y.selected_child(hbus, hpath, 0).await
        {
            return Some(a11y.get_name(&cbus, &cpath).await.unwrap_or_default().trim().to_string());
        }
    }
    // Without `Selection`: the option with the state, among the children and theirs.
    for (hbus, hpath) in holders.iter().skip(1).chain(std::iter::once(&holders[0])) {
        for (cbus, cpath) in a11y.get_children_capped(hbus, hpath, 64).await.list {
            if a11y.get_states(&cbus, &cpath).await.has(STATE_SELECTED) {
                return Some(a11y.get_name(&cbus, &cpath).await.unwrap_or_default().trim().to_string());
            }
        }
    }
    None
}

/// The first element that matches, what is on the screen first (see [`ScreenFirst`]), and whether the search saw the
/// whole tree (only then does finding none mean there is none).
#[allow(clippy::too_many_arguments)]
async fn find_first_matching(
    a11y: &SessionA11y,
    window: &WindowInfo,
    place: Placement,
    bus: &str,
    path: &str,
    role: Option<&str>,
    name: Option<&str>,
    interactive: bool,
    include_hidden: bool,
) -> (Option<NodeData>, bool) {
    // In a browser all nodes of a role are known at once: the first that is shown, else the first; and none means none.
    if let Some(role) = role
        && let Some(found) =
            role_matches(a11y, window, place, (bus, path), RoleQuery { role, name, include_hidden, max_text: DEFAULT_MAX_TEXT })
                .await
    {
        let first = found.into_iter().filter(|(_, _, node)| !interactive || node.is_interactive()).min_by_key(|m| (m.0, m.1));
        return match first {
            Some((_, _, node)) => (Some(placed(a11y, window, place, (bus, path), node).await), true),
            None => (None, true),
        };
    }
    let mut walker = ScreenFirst::new(Visit::root(bus, path, place), include_hidden, MAX_DEPTH_LIMIT);
    let mut cut = false;
    loop {
        if walker.visited >= MAX_VISITED || a11y.is_expired() {
            cut |= walker.unfinished();
            break;
        }
        let Some((visit, states)) = walker.next(a11y, window).await else { break };
        let worth = match (role, name) {
            (None, Some(name)) => worth_reading_named(a11y, &visit, name).await,
            _ => worth_reading(a11y, &visit, role).await,
        };
        match worth {
            None => {
                cut |= !states.is_defunct();
                continue;
            }
            Some(false) => {
                walker.descend(a11y, window, &visit, visit.place, "").await;
                continue;
            }
            Some(true) => {}
        }
        let Some(node) = read_node(a11y, window, visit.place, &visit.bus, &visit.path, DEFAULT_MAX_TEXT).await else {
            cut |= !states.is_defunct();
            continue;
        };
        if node.matches(role, name, interactive) {
            return (Some(node), true);
        }
        walker.descend(a11y, window, &visit, node.place, &node.name).await;
    }
    (None, !(cut || walker.cut || walker.deep))
}

/// Snapshot of a browser's focused editable non-password field captured before a `type` run, so that post-type
/// verification knows what the field has to show: its count less the selection the text replaces, plus the text, and
/// the text where the selection (or the text cursor) was.
#[derive(Debug, Clone)]
pub struct BrowserFieldBaseline {
    dbus_address: String,
    window_id: u64,
    bus: String,
    path: String,
    pub initial_count: usize,
    /// Where the typed text goes: the start of the selection, or the text cursor.
    pub start: usize,
    /// How many characters the selection has, which the typed text replaces.
    pub selected: usize,
    /// Where `start` and `selected` cannot be trusted, what the field had and where its text cursor was: Chromium gives
    /// the ends of a selection wrongly after a character beyond U+FFFF (in "ab🚀cd" the selected "d" as 3..4, "cd"
    /// as 0..0, all of it as 0..4), while its counts, its text and its cursor are right, in characters.
    pub unsure_selection: Option<(Vec<char>, usize)>,
}

/// Whether `after` (with the text cursor at `caret_after`) is `before` (with the text cursor at `caret_before` and a
/// selection of unknown ends that has it at one of them) with that selection replaced by `typed`: the text before it
/// as it was, `typed` up to the cursor, and the text after it as it was.
fn replaced_selection(before: &[char], caret_before: usize, after: &[char], caret_after: usize, typed: &[char]) -> bool {
    let Some(start) = caret_after.checked_sub(typed.len()) else { return false };
    let Some(selected) = (before.len() + typed.len()).checked_sub(after.len()) else { return false };
    let end = start + selected;
    end <= before.len()
        && (caret_before == start || caret_before == end)
        && after.len() >= caret_after
        && before[..start] == after[..start]
        && after[start..caret_after] == *typed
        && before[end..] == after[caret_after..]
}

impl BrowserFieldBaseline {
    /// How many characters the field has once it took `typed`.
    fn expected(&self, typed: usize) -> usize {
        self.initial_count.saturating_sub(self.selected).saturating_add(typed)
    }
}

/// Outcome of verifying a browser `type` burst via AT-SPI `CharacterCount` against its pre-type baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserTypedOutcome {
    /// `CharacterCount` reached `initial_count + typed_chars`. `waited` is false if the immediate check already matched.
    CaughtUp { waited: bool },
    /// `CharacterCount` stopped changing below expected while `ri3` reported no drawing/input activity
    /// (e.g. `maxlength`, `preventDefault()`, or a masked/clamped field).
    Stalled,
    /// Budget expired before `CharacterCount` reached the expected count.
    TimedOut,
    /// Could not read `CharacterCount` (field gone, became password/protected, or AT-SPI unavailable).
    Unavailable,
}

const CONFIRM_POLL: Duration = Duration::from_millis(20);
const STAGNANT_POLLS: u32 = 3;

struct BrowserConfirmCache {
    dbus_address: String,
    atspi: zbus::Connection,
    /// The field that had the focus in a window when looked for last: it is taken again while it still has the
    /// focus, which saves a search of the whole window (about 5 ms in Chromium for each batch that types). Not by
    /// ri3's focus serial, which a browser changes with every text input update.
    window: Option<u64>,
    elem: Option<(String, String)>,
}

static BROWSER_CONFIRM_CACHE: std::sync::Mutex<Option<BrowserConfirmCache>> = std::sync::Mutex::new(None);

async fn get_or_connect_confirm_atspi(
    dbus_address: &str,
    window_id: Option<u64>,
) -> Option<(zbus::Connection, Option<(String, String)>)> {
    let call_timeout = Duration::from_millis(500);
    let (cached_atspi, cached_elem) = {
        let guard = BROWSER_CONFIRM_CACHE.lock().ok()?;
        match guard.as_ref() {
            Some(c) if c.dbus_address == dbus_address => {
                let elem = window_id.filter(|&w| c.window == Some(w)).and_then(|_| c.elem.clone());
                (Some(c.atspi.clone()), elem)
            }
            _ => (None, None),
        }
    };
    let atspi = match cached_atspi {
        Some(conn) => conn,
        None => {
            let session_bus = crate::bus::connect(dbus_address, call_timeout).await.ok()?;
            let bus_proxy = Proxy::new(&session_bus, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus").await.ok()?;
            let atspi_address: String = bus_proxy.call("GetAddress", &()).await.ok()?;
            if atspi_address.is_empty() {
                return None;
            }
            let conn = crate::bus::connect(&atspi_address, call_timeout).await.ok()?;
            if let Ok(mut guard) = BROWSER_CONFIRM_CACHE.lock() {
                *guard = Some(BrowserConfirmCache {
                    dbus_address: dbus_address.to_string(),
                    atspi: conn.clone(),
                    window: None,
                    elem: None,
                });
            }
            conn
        }
    };
    Some((atspi, cached_elem))
}

/// Captures the focused editable non-password field and its current `CharacterCount` in a multi-process browser
/// before typing. Returns `None` immediately (~0.15 ms, zero D-Bus) for non-browsers or secret-protected windows.
pub fn capture_browser_field_baseline(session: &str) -> Option<BrowserFieldBaseline> {
    let status = to_session(session, json!({ "action": "status", "own_titles": true })).ok()?;
    if status["success"] != true || status["user_in_control"] == true {
        return None;
    }
    let focused = status.get("focused")?;
    let window_id = focused["id"].as_u64()?;
    if !crate::domain::is_browser_app_id(focused["app_id"].as_str()) {
        return None;
    }
    let dbus_address = status["dbus_address"].as_str().filter(|s| !s.is_empty())?.to_string();
    let window_pid = focused["pid"].as_u64().map(|p| p as u32);
    let focus_serial = status["focus_serial"].as_u64();
    let active_guards = guards(&status);
    let retired = retired_guards(&status);
    let guarded = active_guards
        .iter()
        .chain(retired.iter())
        .any(|g| g.window == window_id || (window_pid.is_some() && g.pid == window_pid));
    if guarded {
        return None;
    }

    zbus::block_on(async {
        let (atspi, cached_elem) = get_or_connect_confirm_atspi(&dbus_address, Some(window_id)).await?;
        let supervisor_pid = status["supervisor_pid"].as_i64().map(|p| p as i32);
        let screen = status["screen"]
            .as_array()
            .and_then(|a| Some((a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32)))
            .unwrap_or((1280, 800));
        let scale = status["scale"].as_f64().unwrap_or(1.0);
        let mut a11y = SessionA11y {
            screen,
            scale,
            supervisor_pid,
            focus_serial,
            drawn: None,
            guards: active_guards,
            retired,
            windows: Vec::new(),
            atspi,
            verified_buses: HashMap::new(),
            deadline: Instant::now() + Duration::from_millis(600),
        };

        let mut target: Option<(String, String)> = None;
        if let Some((ebus, epath)) = cached_elem {
            let states = a11y.get_states(&ebus, &epath).await;
            if !states.is_defunct()
                && states.is_focused()
                && let Some(role) = a11y.get_role_name(&ebus, &epath).await
            {
                if role == "password text" {
                    return None;
                }
                if states.is_editable() || is_editable_role(&role) {
                    target = Some((ebus, epath));
                }
            }
        }

        if target.is_none() {
            let win_reply = to_session(session, json!({ "action": "windows", "own_titles": true })).ok()?;
            if win_reply["success"] != true {
                return None;
            }
            a11y.windows = win_reply["windows"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(WindowInfo::from_value)
                .collect();
            let window = a11y.target_window(Some(window_id)).ok()?;
            if !a11y.guards_of(&window).is_empty() || !guards_of(&a11y.retired, &a11y.windows, window.id).is_empty() {
                return None;
            }
            let (fbus, fpath, _) = match a11y.frame_for_window(&window).await {
                Ok(Some(f)) => f,
                _ => {
                    if let Ok(mut guard) = BROWSER_CONFIRM_CACHE.lock() {
                        *guard = None;
                    }
                    return None;
                }
            };
            let mut visited = 0usize;
            let mut seen = HashSet::new();
            let (ebus, epath) = find_focused_node(&a11y, &fbus, &fpath, 0, &mut visited, &mut seen).await?;
            let role = a11y.get_role_name(&ebus, &epath).await?;
            if role == "password text" {
                return None;
            }
            let states = a11y.get_states(&ebus, &epath).await;
            if states.is_defunct() || (!states.is_editable() && !is_editable_role(&role)) {
                return None;
            }
            let ifaces = a11y.get_interfaces(&ebus, &epath).await;
            if !ifaces.iter().any(|i| i == IFACE_TEXT) {
                return None;
            }
            if let Ok(mut guard) = BROWSER_CONFIRM_CACHE.lock()
                && let Some(c) = guard.as_mut()
                && c.dbus_address == dbus_address
            {
                c.window = Some(window_id);
                c.elem = Some((ebus.clone(), epath.clone()));
            }
            target = Some((ebus, epath));
        }

        let (bus, path) = target?;
        let count = a11y.get_character_count(&bus, &path).await?;
        if count < 0 {
            return None;
        }
        let (start, end) = a11y.text_selection(&bus, &path).await?;
        let selected = end.saturating_sub(start);
        // A selection in a text with characters beyond U+FFFF (see `unsure_selection`).
        let mut unsure_selection = None;
        if selected > 0 || a11y.call::<_, i32>(&bus, &path, IFACE_TEXT, "GetNSelections", &()).await.is_some_and(|n| n > 0) {
            let text = a11y.call::<_, String>(&bus, &path, IFACE_TEXT, "GetText", &(0i32, -1i32)).await;
            if let Some(text) = text.filter(|t| t.chars().any(|c| u32::from(c) > 0xFFFF)) {
                let caret: i32 = a11y.property(&bus, &path, IFACE_TEXT, "CaretOffset").await?;
                unsure_selection = Some((text.chars().collect(), usize::try_from(caret).ok()?));
            }
        }
        Some(BrowserFieldBaseline {
            dbus_address,
            window_id,
            bus,
            path,
            initial_count: count as usize,
            start,
            selected,
            unsure_selection,
        })
    })
}

/// Checks via AT-SPI whether the browser field captured in `baseline` took `typed`: it has as many characters as it
/// should then (see [`BrowserFieldBaseline::expected`]) and the text where the selection was. Where the text makes the
/// field longer than it was, more characters also count (a field may add some).
///
/// Checks immediately first: if it already matches, returns `CaughtUp { waited: false }` with zero sleep. Otherwise
/// polls up to `budget` (with `SessionA11y.deadline` strictly after `budget` so the final read never expires mid-call),
/// breaking early with `Stalled` if the count stops changing for [`STAGNANT_POLLS`] consecutive observations while
/// `ri3` reports no input/drawing activity (e.g. `maxlength` or `preventDefault`). Never inspects secret-protected
/// windows or password fields; the field's text is only compared, never given out.
pub fn confirm_browser_typed(
    session: &str,
    baseline: &BrowserFieldBaseline,
    typed: &str,
    budget: Duration,
    had_backlog_hint: bool,
    pre_waited_ms: u64,
) -> BrowserTypedOutcome {
    let Ok(status) = to_session(session, json!({ "action": "status", "own_titles": true })) else {
        return BrowserTypedOutcome::Unavailable;
    };
    if status["success"] != true || status["user_in_control"] == true {
        return BrowserTypedOutcome::Unavailable;
    }
    let focused_id = status["focused"]["id"].as_u64();
    let window_pid = status["focused"]["pid"].as_u64().map(|p| p as u32);
    let active_guards = guards(&status);
    let retired = retired_guards(&status);
    let guarded = active_guards
        .iter()
        .chain(retired.iter())
        .any(|g| g.window == baseline.window_id || focused_id == Some(g.window) || (window_pid.is_some() && g.pid == window_pid));
    if guarded {
        return BrowserTypedOutcome::Unavailable;
    }
    let typed_chars = typed.chars().count();
    let expected = baseline.expected(typed_chars);
    let grows = expected > baseline.initial_count;

    zbus::block_on(async {
        let started = Instant::now();
        let overall_deadline = started + budget;
        let Some((atspi, _)) = get_or_connect_confirm_atspi(&baseline.dbus_address, None).await else {
            return BrowserTypedOutcome::Unavailable;
        };
        let a11y = SessionA11y {
            screen: (1280, 800),
            scale: 1.0,
            supervisor_pid: None,
            focus_serial: None,
            drawn: None,
            guards: Vec::new(),
            retired: Vec::new(),
            windows: Vec::new(),
            atspi,
            verified_buses: HashMap::new(),
            // Keep AT-SPI deadline strictly past the polling budget so the final probe cannot self-expire.
            deadline: overall_deadline + Duration::from_millis(500),
        };

        // Taken: as many characters as it should have, and the text where it went. Before the browser took it, a field
        // whose selection the text replaces may have as many characters as after, or more.
        let a11y = &a11y;
        let typed_text: Vec<char> = typed.chars().collect();
        let typed_text = &typed_text;
        let took = |count: i32| async move {
            let Ok(count) = usize::try_from(count) else { return false };
            if let Some((before, caret_before)) = &baseline.unsure_selection {
                // As many characters as there may be (the selection had at least none), then the whole text.
                if count > before.len() + typed_chars || count < typed_chars {
                    return false;
                }
                let Some(after) = a11y.call::<_, String>(&baseline.bus, &baseline.path, IFACE_TEXT, "GetText", &(0i32, -1i32)).await
                else {
                    return false;
                };
                let Some(caret) = a11y.property::<i32>(&baseline.bus, &baseline.path, IFACE_TEXT, "CaretOffset").await else {
                    return false;
                };
                let after: Vec<char> = after.chars().collect();
                return usize::try_from(caret)
                    .is_ok_and(|caret| replaced_selection(before, *caret_before, &after, caret, typed_text));
            }
            if grows && count > expected {
                return true;
            }
            if count != expected {
                return false;
            }
            let (from, to) = (baseline.start, baseline.start + typed_chars);
            match (i32::try_from(from), i32::try_from(to)) {
                (Ok(from), Ok(to)) if typed.len() <= MAX_REPLY / 2 => a11y
                    .call::<_, String>(&baseline.bus, &baseline.path, IFACE_TEXT, "GetText", &(from, to))
                    .await
                    .is_some_and(|text| text == typed),
                _ => grows,
            }
        };
        let Some(first_count) = a11y.get_character_count(&baseline.bus, &baseline.path).await else {
            return BrowserTypedOutcome::Unavailable;
        };
        if took(first_count).await {
            return BrowserTypedOutcome::CaughtUp { waited: false };
        }
        let mut last_count = first_count;
        let mut stagnant: u32 = 1;
        let mut last_change_at = started;
        let mut changed_during_poll = false;

        loop {
            if stagnant >= STAGNANT_POLLS
                && let Ok(st) = to_session(session, json!({ "action": "status" }))
                && st["success"] == true
            {
                let input_busy = st["input_busy"] == true;
                let still_ms = st["still_ms"].as_u64().unwrap_or(0);
                let burst_backlog = st["burst_had_backlog"] == true;
                // Never treat pre-type quiet time (before our typing finished) as post-type stillness.
                let since_change_ms = if changed_during_poll {
                    last_change_at.elapsed().as_millis() as u64
                } else {
                    pre_waited_ms.saturating_add(started.elapsed().as_millis() as u64)
                };
                let quiet_ms = still_ms.min(since_change_ms);
                let need_quiet = if had_backlog_hint || burst_backlog {
                    (300 + (typed_chars as u64) / 3).min(1500)
                } else {
                    80
                };
                if !input_busy && quiet_ms >= need_quiet {
                    return BrowserTypedOutcome::Stalled;
                }
            }
            let now = Instant::now();
            if now >= overall_deadline {
                return BrowserTypedOutcome::TimedOut;
            }
            std::thread::sleep(CONFIRM_POLL.min(overall_deadline.saturating_duration_since(now)));
            let Some(count) = a11y.get_character_count(&baseline.bus, &baseline.path).await else {
                return BrowserTypedOutcome::Unavailable;
            };
            if took(count).await {
                return BrowserTypedOutcome::CaughtUp { waited: true };
            }
            if count != last_count {
                last_count = count;
                stagnant = 1;
                last_change_at = Instant::now();
                changed_during_poll = true;
            } else {
                stagnant = stagnant.saturating_add(1);
            }
        }
    })
}

/// Tells ri3 that the browser in `window` took the keys it got (`renderer_confirmed`): a wait for what they do
/// succeeded there, so a picture after a burst of keys need not wait 5 ms a key for its renderer (ri3 `wait.rs`,
/// `RENDERER_PER_KEY`), nor say `renderer_unconfirmed`. ri3 takes it only for the window with the focus, which got the
/// keys.
///
/// Honest where the wait saw the end of the input, not a moment on the way: a renderer takes its input in order, and
/// its accessibility tree is what it made of it, so a value only the last key leads to is there only once it took that
/// key. What the agent waited for is its word, and the guide asks for what the last key does. Of the waits that count,
/// only where what they waited for was not so at their first look and came while they waited: a value, a state or an
/// element that was there before (another field the keys did not change, a counter whose length was 5 before as after,
/// a button that is always enabled) says nothing about the keys (round 6: `settled` at 427 of 5000 keys):
/// - `wait_for_value` with `equals` or `length`: one exact value. `contains`, `min_length`, `non_empty` and `not_equals`
///   hold on the way too (`K1` is in `K12`), and do not count.
/// - `wait_for_state` and `wait_for_element` (also `absent`).
///
/// With `confirm_renderer: true` the agent says that what it waits for is the final result, and any of them confirms
/// once it holds, also at the first look.
fn confirm_renderer(session: &str, window: &WindowInfo) {
    let _ = to_session(session, json!({ "action": "renderer_confirmed", "window": window.id }));
}

/// Whether a wait whose condition holds now confirms the renderer (see [`confirm_renderer`]): it did not at the first
/// look, or the agent says it is the final result. `counts`: the kind of condition counts at all.
fn confirms(params: &Value, counts: bool, held_at_first_look: bool) -> bool {
    params["confirm_renderer"] == true || (counts && !held_at_first_look)
}

/// Waits until an AT-SPI element matching `id` or `role`/`name` exists in the focused (or specified) window, or with
/// `absent` until there is none: a search of the whole tree found none, the element is gone, or the window it was asked
/// for closed. Refuses immediately with `secret_protected` if the window may still show a secret.
pub fn wait_for_element(session: &str, params: &Value) -> Reply {
    let id = params["id"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let role = params["role"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let name = params["name"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    if id.is_none() && role.is_none() && name.is_none() {
        return Err(Failure::from("wait_for_element needs id, or role and/or name"));
    }
    let interactive = params["interactive"] == true;
    let include_hidden = params["include_hidden"] == true;
    let absent = params["absent"] == true;
    let window_id = params["window"].as_u64();
    let timeout_s = parse_wait_timeout(&params["timeout"])?;
    let gone = |started: Instant| json!({ "success": true, "absent": true, "waited_ms": started.elapsed().as_millis() as u64 });
    // Whether what it waits for was so at the first look (see `confirm_renderer`).
    let mut first_look: Option<bool> = None;

    zbus::block_on(async {
        let started = Instant::now();
        let overall_deadline = started + Duration::from_secs_f64(timeout_s);
        let mut a11y = SessionA11y::connect(session, false).await?;
        loop {
            // Whether the search saw the whole tree: only then does finding nothing mean there is nothing.
            let complete;
            let now = Instant::now();
            let remaining = overall_deadline.saturating_duration_since(now);
            a11y.deadline = now + remaining.clamp(Duration::from_millis(500), ACTION_DEADLINE);

            let window = match a11y.action_window(params, Access::Read) {
                Ok(w) => w,
                // The window it was asked for closed, and what was in it with it.
                Err(err) if absent && window_id.is_some() && err.code == "not_found" => return Ok(gone(started)),
                Err(_) if now < overall_deadline => {
                    first_look.get_or_insert(false);
                    std::thread::sleep(WAIT_POLL.min(remaining));
                    a11y.refresh(session)?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            // Never inspect or leak existence of elements on a secret-protected window.
            check_pages_gone(&mut a11y, session, &window).await?;

            let found = if let Some(ref id_str) = id {
                let Some((bus, path)) = decode_id(id_str) else {
                    return Err(Failure::new("invalid_params", format!("invalid element id {id_str:?}")));
                };
                match a11y.window_for_node(&bus, &path, window_id, params).await {
                    Ok((w, place)) => {
                        a11y.check_pin(params, &w, Access::Read)?;
                        check_pages_gone(&mut a11y, session, &w).await?;
                        let node = read_node(&a11y, &w, place, &bus, &path, DEFAULT_MAX_TEXT).await;
                        complete = node.is_some() || a11y.attached(&bus, &path).await == Some(false);
                        node.filter(|n| include_hidden || n.states.is_visible()).map(|n| (w, n))
                    }
                    Err(err) if matches!(err.code, "secret_protected" | "ambiguous_window" | "invalid_params") => {
                        return Err(err);
                    }
                    // Gone, or no longer in a window of the session; unclear only if there was no answer in time.
                    Err(err) => {
                        complete = err.code != "timeout";
                        None
                    }
                }
            } else {
                let root = match a11y.frame_of(&window, params).await {
                    Ok(Some((fbus, fpath, place))) => match a11y.search_root(params, (fbus, fpath)).await {
                        Ok((rbus, rpath)) => Ok(Some((rbus, rpath, place))),
                        Err(err) if matches!(err.code, "not_found" | "a11y_unavailable") => Ok(None),
                        Err(err) => Err(err),
                    },
                    other => other,
                };
                match root {
                    Ok(Some((fbus, fpath, place))) => {
                        let (found, whole) = find_first_matching(
                            &a11y,
                            &window,
                            place,
                            &fbus,
                            &fpath,
                            role.as_deref(),
                            name.as_deref(),
                            interactive,
                            include_hidden,
                        )
                        .await;
                        complete = whole;
                        found.map(|n| (window.clone(), n))
                    }
                    Ok(None) => {
                        complete = false;
                        None
                    }
                    Err(err) if err.code == "ambiguous_window" => return Err(err),
                    Err(_) => {
                        complete = false;
                        None
                    }
                }
            };

            let held = if absent { found.is_none() && complete } else { found.is_some() };
            let confirmed = confirms(params, true, *first_look.get_or_insert(held));
            match found {
                None if absent && complete => {
                    if confirmed {
                        confirm_renderer(session, &window);
                    }
                    return Ok(gone(started));
                }
                Some((win, node)) if !absent => {
                    if confirmed {
                        confirm_renderer(session, &win);
                    }
                    a11y.refresh(session)?;
                    a11y.deadline = Instant::now() + VERIFY_DEADLINE;
                    check_pages_gone(&mut a11y, session, &win).await?;
                    let serials: Vec<u64> = a11y.guards_of(&win).iter().map(|g| g.serial).collect();
                    if !serials.is_empty() {
                        to_session(session, json!({ "action": "secret_guard_lift", "serials": serials }))?;
                    }
                    let waited_ms = started.elapsed().as_millis() as u64;
                    return Ok(json!({
                        "success": true,
                        "element": node.to_json(None),
                        "window": win.summary(),
                        "waited_ms": waited_ms,
                    }));
                }
                _ => {}
            }

            if Instant::now() >= overall_deadline {
                let what = format!(
                    "(id={:?}, role={:?}, name={:?})",
                    id.as_deref().unwrap_or("*"),
                    role.as_deref().unwrap_or("*"),
                    name.as_deref().unwrap_or("*"),
                );
                let message = match (absent, complete) {
                    (false, true) => format!("no matching element appeared within {timeout_s} s {what}"),
                    (false, false) => format!(
                        "no matching element was found within {timeout_s} s {what}, but the accessibility tree was not \
                         searched in full (too large, or it did not answer), so there may be one"
                    ),
                    (true, true) => format!("a matching element is still there after {timeout_s} s {what}"),
                    (true, false) => format!(
                        "could not tell within {timeout_s} s that no matching element is left {what}: the accessibility \
                         tree did not answer in full"
                    ),
                };
                // Whether the answer is known: `if` in a batch tells a condition that is false from one it could not
                // check (`tree_incomplete`).
                let mut reply = Failure::new("timeout", message).reply();
                if !complete {
                    reply["tree_incomplete"] = json!(true);
                }
                return Ok(reply);
            }
            let sleep_for = WAIT_POLL.min(overall_deadline.saturating_duration_since(Instant::now()));
            if !sleep_for.is_zero() {
                std::thread::sleep(sleep_for);
            }
            a11y.refresh(session)?;
        }
    })
}

/// Waits until an AT-SPI element's text or value satisfies `equals`, `not_equals`, `contains`, `length`, `min_length`
/// or `non_empty`. Refuses immediately with `secret_protected` for protected windows and password fields.
pub fn wait_for_value(session: &str, params: &Value) -> Reply {
    let id = params["id"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let role = params["role"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let name = params["name"].as_str().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    if id.is_none() && role.is_none() && name.is_none() {
        return Err(Failure::from("wait_for_value needs id, or role and/or name"));
    }
    if role.as_deref().is_some_and(|r| r.contains("password")) {
        return Err(Failure::new("secret_protected", "cannot inspect the value or text of a password field"));
    }
    let cond = ValueCondition::from_params(params)?;
    let timeout_s = parse_wait_timeout(&params["timeout"])?;

    zbus::block_on(async {
        let started = Instant::now();
        let overall_deadline = started + Duration::from_secs_f64(timeout_s);
        let mut a11y = SessionA11y::connect(session, false).await?;
        let mut last_len: Option<(WindowInfo, usize)> = None;
        // Whether the value matched at the first look (see `confirm_renderer`).
        let mut first_look: Option<bool> = None;

        loop {
            let now = Instant::now();
            let remaining = overall_deadline.saturating_duration_since(now);
            a11y.deadline = now + remaining.clamp(Duration::from_millis(500), ACTION_DEADLINE);

            let window = match a11y.action_window(params, Access::Read) {
                Ok(w) => w,
                Err(_) if now < overall_deadline => {
                    std::thread::sleep(WAIT_POLL.min(remaining));
                    a11y.refresh(session)?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            check_pages_gone(&mut a11y, session, &window).await?;

            let resolved = match resolve_element(&mut a11y, params, Prefer::Value, Access::Read).await {
                Ok(pair) => Some(pair),
                Err(err) if matches!(err.code, "invalid_params" | "ambiguous_window" | "secret_protected" | "focus_changed" | "window_gone") => {
                    return Err(err);
                }
                Err(_) => None,
            };

            if let Some((win, node)) = resolved {
                check_pages_gone(&mut a11y, session, &win).await?;
                if node.role == "password text" {
                    return Err(Failure::new("secret_protected", "cannot inspect the value or text of a password field"));
                }
                let (text, len) = read_element_value(&a11y, &node, cond.needs_full_text()).await;
                let matched = cond.matches(&text, len);
                let held_at_first = *first_look.get_or_insert(matched);
                if matched {
                    a11y.refresh(session)?;
                    a11y.deadline = Instant::now() + VERIFY_DEADLINE;
                    check_pages_gone(&mut a11y, session, &win).await?;
                    if confirms(params, cond.is_exact(), held_at_first) {
                        confirm_renderer(session, &win);
                    }
                    let serials: Vec<u64> = a11y.guards_of(&win).iter().map(|g| g.serial).collect();
                    if !serials.is_empty() {
                        to_session(session, json!({ "action": "secret_guard_lift", "serials": serials }))?;
                    }
                    let preview = truncate_text(&text, DEFAULT_MAX_TEXT);
                    let truncated = len > preview.chars().count();
                    let waited_ms = started.elapsed().as_millis() as u64;
                    let mut reply = json!({
                        "success": true,
                        "element": {
                            "id": node.id,
                            "role": node.role,
                            "name": node.name,
                            "rect": node.rect,
                        },
                        "value": preview,
                        "length": len,
                        "window": win.summary(),
                        "waited_ms": waited_ms,
                    });
                    if truncated {
                        reply["truncated"] = json!(true);
                    }
                    return Ok(reply);
                }
                last_len = Some((win, len));
            } else {
                first_look.get_or_insert(false);
            }

            if Instant::now() >= overall_deadline {
                a11y.refresh(session)?;
                a11y.deadline = Instant::now() + VERIFY_DEADLINE;
                let check_win = last_len.as_ref().map_or(&window, |(w, _)| w);
                check_pages_gone(&mut a11y, session, check_win).await?;
                let observed = match last_len {
                    Some((_, len)) => format!("; last observed length={len}"),
                    None => "; element not found".to_string(),
                };
                return Err(Failure::new(
                    "timeout",
                    format!("element value did not match within {timeout_s} s{observed}"),
                ));
            }
            let sleep_for = WAIT_POLL.min(overall_deadline.saturating_duration_since(Instant::now()));
            if !sleep_for.is_zero() {
                std::thread::sleep(sleep_for);
            }
            a11y.refresh(session)?;
        }
    })
}

/// The states `wait_for_state` waits for, as agents name them.
pub const WAITABLE_STATES: &[(&str, u32)] = &[
    ("checked", STATE_CHECKED),
    ("selected", STATE_SELECTED),
    ("enabled", STATE_ENABLED),
    ("focused", STATE_FOCUSED),
    ("expanded", STATE_EXPANDED),
    ("pressed", STATE_PRESSED),
    ("editable", STATE_EDITABLE),
    ("busy", STATE_BUSY),
    ("indeterminate", STATE_INDETERMINATE),
    ("invalid", STATE_INVALID_ENTRY),
    ("visible", STATE_SHOWING),
];

/// Short summary of an element for replies: without its name where its window may show a secret.
fn summary(a11y: &SessionA11y, window: &WindowInfo, node: &NodeData) -> Value {
    if a11y.guards_of(window).is_empty() {
        json!({ "id": node.id, "role": node.role, "name": node.name, "rect": node.rect })
    } else {
        json!({ "id": node.id, "role": node.role, "rect": node.rect })
    }
}

/// Waits until an element (by `id` or `role`/`name`) has `state` (`value`: true, the default) or has not (false):
/// checked, selected, enabled, focused, expanded …
pub fn wait_for_state(session: &str, params: &Value) -> Reply {
    let state = params["state"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    let Some(&(state_name, bit)) = WAITABLE_STATES.iter().find(|(name, _)| *name == state) else {
        let names: Vec<&str> = WAITABLE_STATES.iter().map(|(name, _)| *name).collect();
        return Err(Failure::new("invalid_params", format!("state must be one of {}", names.join(", "))));
    };
    let wanted = match &params["value"] {
        Value::Null => true,
        Value::Bool(b) => *b,
        _ => return Err(Failure::from("value must be a boolean")),
    };
    let timeout_s = parse_wait_timeout(&params["timeout"])?;
    zbus::block_on(async {
        let started = Instant::now();
        let overall_deadline = started + Duration::from_secs_f64(timeout_s);
        let mut a11y = SessionA11y::connect(session, false).await?;
        let mut last: Option<StateSet> = None;
        // Whether the element had the state at the first look (see `confirm_renderer`).
        let mut first_look: Option<bool> = None;
        loop {
            let now = Instant::now();
            a11y.deadline = now + overall_deadline.saturating_duration_since(now).clamp(Duration::from_millis(500), ACTION_DEADLINE);
            let resolved = match a11y.action_window(params, Access::Read) {
                Ok(window) => {
                    check_pages_gone(&mut a11y, session, &window).await?;
                    match resolve_element(&mut a11y, params, Prefer::Interactive, Access::Read).await {
                        Ok(pair) => Some(pair),
                        Err(err) if matches!(err.code, "invalid_params" | "ambiguous_window" | "secret_protected") => {
                            return Err(err);
                        }
                        Err(_) => None,
                    }
                }
                Err(err) if now >= overall_deadline => return Err(err),
                Err(_) => None,
            };
            let held = resolved.as_ref().is_some_and(|(_, node)| node.states.has(bit) == wanted);
            let confirmed = confirms(params, true, *first_look.get_or_insert(held));
            if let Some((window, node)) = resolved {
                check_pages_gone(&mut a11y, session, &window).await?;
                if node.states.has(bit) == wanted {
                    if confirmed {
                        confirm_renderer(session, &window);
                    }
                    return Ok(json!({
                        "success": true,
                        "element": summary(&a11y, &window, &node),
                        "state": state_name,
                        "value": wanted,
                        "states": node.states.names(),
                        "waited_ms": started.elapsed().as_millis() as u64,
                    }));
                }
                last = Some(node.states);
            }
            if Instant::now() >= overall_deadline {
                let seen = match last {
                    Some(states) => format!("; its states: {}", states.names().join(", ")),
                    None => "; no matching element was found".into(),
                };
                let not = if wanted { "" } else { "not " };
                return Err(Failure::new("timeout", format!("the element was not {not}{state_name} within {timeout_s} s{seen}")));
            }
            std::thread::sleep(WAIT_POLL.min(overall_deadline.saturating_duration_since(Instant::now())));
            a11y.refresh(session)?;
        }
    })
}

/// Roles of the options in a list or a combo box.
fn is_option_role(role: &str) -> bool {
    matches!(role, "list item" | "menu item" | "check menu item" | "radio menu item" | "tree item" | "option")
}

/// An option of a list: where it is in the tree, its name, its parent, and its place among its parent's children
/// and among all options.
struct ListOption {
    bus: String,
    path: String,
    name: String,
    parent: (String, String),
    in_parent: i32,
    ordinal: i32,
}

/// The options of a list or a combo box (a `<select>` has them in a hidden menu), shown or not, at most 500.
async fn list_options(a11y: &SessionA11y, bus: &str, path: &str) -> Vec<ListOption> {
    let mut options = Vec::new();
    let mut queue = vec![((bus.to_string(), path.to_string()), 0usize)];
    let mut visited = 0;
    while let Some(((pbus, ppath), depth)) = queue.pop() {
        let children = a11y.get_children_capped(&pbus, &ppath, MAX_CHILDREN_PER_NODE).await.list;
        let mut later = Vec::new();
        for (index, (cbus, cpath)) in children.into_iter().enumerate() {
            visited += 1;
            if visited > 2000 || options.len() >= 500 || a11y.is_expired() {
                return options;
            }
            let Some(role) = a11y.get_role_name(&cbus, &cpath).await else { continue };
            if is_option_role(&role) {
                let name = a11y.get_name(&cbus, &cpath).await.unwrap_or_default().trim().to_string();
                let ordinal = options.len() as i32;
                options.push(ListOption {
                    bus: cbus,
                    path: cpath,
                    name,
                    parent: (pbus.clone(), ppath.clone()),
                    in_parent: index as i32,
                    ordinal,
                });
            } else if depth < 3 && !role.contains("separator") {
                later.push(((cbus, cpath), depth + 1));
            }
        }
        // Depth first, in order.
        queue.extend(later.into_iter().rev());
    }
    options
}

/// Whether `option` cannot be chosen: neither enabled nor sensitive (`<option disabled>`, an insensitive GTK item),
/// where its toolkit says so of options at all (another option of the list is). Chromium chooses it anyway when asked
/// through AT-SPI, and the page runs its `onchange`.
async fn option_disabled(a11y: &SessionA11y, options: &[ListOption], option: &ListOption) -> bool {
    let usable = |states: StateSet| states.has(STATE_ENABLED) || states.has(STATE_SENSITIVE);
    if usable(a11y.get_states(&option.bus, &option.path).await) {
        return false;
    }
    for other in options.iter().filter(|o| o.ordinal != option.ordinal).take(20) {
        if usable(a11y.get_states(&other.bus, &other.path).await) {
            return true;
        }
    }
    false
}

/// Whether `option` is the one chosen in `list`: it has the state, and the list says so where it says (a `<select>`).
async fn option_chosen(a11y: &SessionA11y, list: &NodeData, option: &ListOption) -> bool {
    a11y.get_states(&option.bus, &option.path).await.has(STATE_SELECTED)
        && chosen_option(a11y, &list.bus, &list.path).await.is_none_or(|shown| shown == option.name)
}

/// Chooses an option (`option` by name: exact, ignoring case, else the first that starts with it, else contains it;
/// or `option_index`) in a list or combo box by id or role/name: through the list's AT-SPI `Selection`, the option's
/// action (Chromium's `select`), or its parent's `Selection`; and checks that the list then shows it.
pub fn select_option(session: &str, params: &Value) -> Reply {
    let wanted_name = params["option"].as_str().map(|s| s.trim().to_lowercase());
    let wanted_index = params["option_index"].as_u64();
    if wanted_name.is_none() == wanted_index.is_none() {
        return Err(Failure::from("select_option needs option (a name) or option_index"));
    }
    zbus::block_on(async {
        let mut a11y = SessionA11y::connect(session, true).await?;
        let (window, node) = resolve_element(&mut a11y, params, Prefer::Choice, Access::Write).await?;
        refuse_disabled(&a11y, &window, &node, "nothing was chosen").await?;
        let options = list_options(&a11y, &node.bus, &node.path).await;
        let tainted = !a11y.guards_of(&window).is_empty();
        let pick = match (&wanted_name, wanted_index) {
            (_, Some(index)) => options.iter().find(|o| o.ordinal as u64 == index),
            (Some(name), None) => {
                let lower = |o: &&ListOption| o.name.to_lowercase();
                options
                    .iter()
                    .find(|o| lower(o) == *name)
                    .or_else(|| options.iter().find(|o| lower(o).starts_with(name.as_str())))
                    .or_else(|| options.iter().find(|o| lower(o).contains(name.as_str())))
            }
            (None, None) => None,
        };
        let Some(option) = pick else {
            let mut message = format!("no such option in the {} ({} options", node.role, options.len());
            if !tainted && !options.is_empty() {
                let names: Vec<&str> = options.iter().take(20).map(|o| o.name.as_str()).collect();
                message.push_str(&format!(": {}", names.join(", ")));
            }
            message.push(')');
            return Err(Failure::new("not_found", message));
        };
        let mut reply = json!({ "success": true, "element": summary(&a11y, &window, &node), "option": option.name, "index": option.ordinal });
        if tainted {
            reply["option"] = Value::Null;
        }
        if option_chosen(&a11y, &node, option).await {
            reply["method"] = json!("none");
            return Ok(reply);
        }
        if option_disabled(&a11y, &options, option).await {
            let which = if tainted { "that option".to_string() } else { format!("the option {:?}", option.name) };
            return Err(Failure::new("disabled", format!("{which} is disabled, so it cannot be chosen; nothing was done")));
        }
        let has = |ifaces: &[String], iface: &str| ifaces.iter().any(|i| i == iface);
        let option_ifaces = a11y.get_interfaces(&option.bus, &option.path).await;
        let parent_ifaces = a11y.get_interfaces(&option.parent.0, &option.parent.1).await;
        let mut tried = Vec::new();
        for method in ["selection", "action", "parent_selection"] {
            let done = match method {
                // GTK's combo box chooses its n-th item so.
                "selection" if has(&node.interfaces, IFACE_SELECTION) => {
                    let index = if option.parent == (node.bus.clone(), node.path.clone()) { option.in_parent } else { option.ordinal };
                    a11y.call::<_, bool>(&node.bus, &node.path, IFACE_SELECTION, "SelectChild", &(index,)).await
                }
                // Chromium's options of a <select> have `select`.
                "action" if has(&option_ifaces, IFACE_ACTION) => {
                    let actions = a11y.get_actions(&option.bus, &option.path).await;
                    let wanted = ["select", "click", "activate", "press"];
                    let index = wanted
                        .iter()
                        .find_map(|w| actions.iter().position(|a| a.eq_ignore_ascii_case(w)))
                        .or_else(|| actions.first().filter(|a| a.is_empty()).map(|_| 0));
                    match index {
                        Some(i) => a11y.do_action(&option.bus, &option.path, i as i32).await.ok(),
                        None => None,
                    }
                }
                "parent_selection" if option.parent != (node.bus.clone(), node.path.clone()) && has(&parent_ifaces, IFACE_SELECTION) => {
                    a11y.call::<_, bool>(&option.parent.0, &option.parent.1, IFACE_SELECTION, "SelectChild", &(option.in_parent,)).await
                }
                _ => continue,
            };
            tried.push(method);
            if done != Some(true) {
                continue;
            }
            // The list shows it once the app took it: a browser's renderer, or GTK's main loop.
            let until = Instant::now() + Duration::from_millis(1500);
            a11y.deadline = until + Duration::from_millis(500);
            while Instant::now() < until {
                if option_chosen(&a11y, &node, option).await {
                    reply["method"] = json!(method);
                    return Ok(reply);
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        if tried.is_empty() {
            return Err(Failure::new("failed", format!("the {} offers no way to choose an option through accessibility", node.role)));
        }
        Err(Failure::new(
            "failed",
            format!("the option was asked for ({}), but the {} did not show it as chosen within 1.5 s", tried.join(", "), node.role),
        ))
    })
}

/// Whether an element is on the screen: its middle on it, and shown (Chromium takes that away from what is scrolled
/// out of its page or a box in it).
fn on_screen(rect: Option<[i32; 4]>, states: StateSet, screen: (i32, i32)) -> bool {
    center_on_screen(rect, screen).is_some() && states.has(STATE_SHOWING)
}

/// Scrolls an element (by `id` or `role`/`name`) into view: AT-SPI `Component.ScrollTo`, else by giving it the focus;
/// checks that it is on the screen then, and gives its new rect.
pub fn scroll_into_view(session: &str, params: &Value) -> Reply {
    // AT-SPI's ATSPI_SCROLL_ANYWHERE.
    const ANYWHERE: u32 = 6;
    zbus::block_on(async {
        let mut a11y = SessionA11y::connect(session, true).await?;
        let mut params = params.clone();
        params["include_hidden"] = json!(true);
        let (window, node) = resolve_element(&mut a11y, &params, Prefer::Interactive, Access::Write).await?;
        let mut reply = json!({ "success": true, "element": summary(&a11y, &window, &node) });
        if on_screen(node.rect, node.states, a11y.screen) {
            reply["method"] = json!("none");
            return Ok(reply);
        }
        let has_component = node.interfaces.iter().any(|i| i == IFACE_COMPONENT);
        for method in ["scroll_to", "focus"] {
            let done = match method {
                "scroll_to" if has_component => a11y.call::<_, bool>(&node.bus, &node.path, IFACE_COMPONENT, "ScrollTo", &(ANYWHERE,)).await,
                "focus" if has_component && node.states.has(STATE_FOCUSABLE) => a11y.grab_focus(&node.bus, &node.path).await.ok(),
                _ => continue,
            };
            if done != Some(true) {
                continue;
            }
            let until = Instant::now() + Duration::from_millis(1500);
            a11y.deadline = until + Duration::from_millis(500);
            while Instant::now() < until {
                let rect = a11y.get_extents(&node.bus, &node.path).await.and_then(|ext| a11y.map_rect(&window, node.place, ext));
                let states = a11y.get_states(&node.bus, &node.path).await;
                if on_screen(rect, states, a11y.screen) {
                    reply["element"]["rect"] = json!(rect);
                    reply["method"] = json!(method);
                    return Ok(reply);
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        Err(Failure::new("failed", "could not scroll the element into view: it is still off the screen"))
    })
}

#[derive(Debug, Clone)]
struct FrameCandidate {
    bus: String,
    path: String,
    pid_matches: bool,
    exact_title: bool,
    partial_title: bool,
    app_id_matches: bool,
    visible: bool,
}

/// Picks a single unambiguous AT-SPI frame candidate for a compositor window, refusing with `ambiguous_window` whenever
/// several match equally. Never uses delayed `STATE_ACTIVE` to guess between ties.
fn pick_unique_frame(candidates: &[FrameCandidate]) -> Result<Option<(String, String)>, Failure> {
    if candidates.is_empty() {
        return Ok(None);
    }
    let score = |c: &FrameCandidate| -> i32 {
        let mut s = 0;
        if c.pid_matches {
            s += 100;
        }
        if c.exact_title {
            s += 80;
        } else if c.partial_title {
            s += 30;
        }
        if c.app_id_matches {
            s += 15;
        }
        if c.visible {
            s += 10;
        }
        s
    };
    let best_score = candidates.iter().map(score).max().unwrap_or(0);
    let top: Vec<&FrameCandidate> = candidates.iter().filter(|c| score(c) == best_score).collect();
    if top.len() == 1 {
        Ok(Some((top[0].bus.clone(), top[0].path.clone())))
    } else {
        Err(Failure::new(
            "ambiguous_window",
            "multiple AT-SPI frames match this window equally; cannot disambiguate safely",
        ))
    }
}

/// Binds a window (a secret goes into, or a pinned batch acts in) to one of the live AT-SPI frames `(bus, path, name)`
/// of its process: only if no other window of that process in the session has the same title, and exactly one frame
/// has that title as its name; where none has, the one frame named like it with something added ([`named_like`]: an
/// Incognito window's), among those named like none of the process's windows, and that no other of them is named like
/// as closely. Two browser windows of one process with the same title, or a frame whose name could not be read, are
/// refused rather than guessed. `None`: the process has no frames, so no accessibility tree to check.
///
/// A window without a title only with `untitled`, and only if it is the one untitled window of its process and exactly
/// one frame is left once those named like its other windows are set aside: GTK's questions have no title, and the
/// name of their kind ("Question") in AT-SPI. A frame of a window the compositor does not show leaves two, and refuses.
fn bind_frame(
    windows: &[WindowInfo],
    window: &WindowInfo,
    frames: Vec<(String, String, Option<String>)>,
    untitled: bool,
) -> Result<Option<(String, String)>, Failure> {
    if frames.is_empty() {
        return Ok(None);
    }
    let ambiguous = || Failure::new("ambiguous_window", "the window cannot be told apart from another one");
    let title = window.title.as_deref().unwrap_or("");
    if title.is_empty() && !untitled {
        return Err(ambiguous());
    }
    let titles: Vec<&str> =
        windows.iter().filter(|w| w.pid == window.pid).map(|w| w.title.as_deref().unwrap_or("")).collect();
    let twins = titles.iter().filter(|t| **t == title).count();
    if twins != 1 || frames.iter().any(|(_, _, name)| name.is_none()) {
        return Err(ambiguous());
    }
    let named = |name: &str| if title.is_empty() { name.is_empty() || !titles.contains(&name) } else { name == title };
    let mut named: Vec<(String, String, String)> = frames
        .iter()
        .filter(|(_, _, name)| name.as_deref().is_some_and(named))
        .map(|(b, p, n)| (b.clone(), p.clone(), n.clone().unwrap_or_default()))
        .collect();
    match named.len() {
        1 => return Ok(named.pop().map(|(b, p, _)| (b, p))),
        0 if !title.is_empty() => {}
        _ => return Err(ambiguous()),
    }
    // Named like it with more (see `named_like`): only among the frames named like none of the process's windows, and
    // only the one frame that is so for this window and for none of those other windows more closely or as closely.
    let others: Vec<&str> = titles
        .iter()
        .copied()
        .filter(|t| !t.is_empty() && *t != title && !frames.iter().any(|(_, _, n)| n.as_deref() == Some(*t)))
        .collect();
    let left: Vec<(&str, &str, &str)> = frames
        .iter()
        .filter_map(|(b, p, n)| Some((b.as_str(), p.as_str(), n.as_deref()?)))
        .filter(|(_, _, n)| !titles.contains(n))
        .collect();
    for closeness in [Likeness::Annotated, Likeness::Words] {
        let close = |name: &str, title: &str| named_like(name, title).is_some_and(|l| l <= closeness);
        let found: Vec<&(&str, &str, &str)> = left.iter().filter(|(_, _, n)| close(n, title)).collect();
        match found.as_slice() {
            [] => continue,
            [(b, p, n)] if !others.iter().any(|t| close(n, t)) => return Ok(Some((b.to_string(), p.to_string()))),
            _ => return Err(ambiguous()),
        }
    }
    Err(ambiguous())
}

/// How a frame's name is like a window's title beyond being the same, closest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Likeness {
    /// The title and something after it: Chromium names the frame of an Incognito window "TITLE (Incognito)", of a
    /// guest's "TITLE (Guest)", in the language of the browser.
    Annotated,
    /// The title's words in order among more, from its first word on: Chromium names a frame after the tab with what it
    /// does besides ("Song - Audio playing - Chromium" for "Song - Chromium").
    Words,
}

/// Whether, and how closely, an AT-SPI frame named `name` is named like the window `title` with something added (see
/// [`Likeness`]); `None` where it is not, or is the same.
fn named_like(name: &str, title: &str) -> Option<Likeness> {
    if title.trim().is_empty() || name == title {
        return None;
    }
    if name.strip_prefix(title).is_some_and(|rest| rest.starts_with(char::is_whitespace)) {
        return Some(Likeness::Annotated);
    }
    let (name, title): (Vec<&str>, Vec<&str>) = (name.split_whitespace().collect(), title.split_whitespace().collect());
    if name.len() <= title.len() || name.first() != title.first() {
        return None;
    }
    let mut words = name.iter();
    title.iter().all(|t| words.any(|n| n == t)).then_some(Likeness::Words)
}

/// Strictly matches a confirmed AT-SPI window frame `(pid, title)` to a unique session window.
/// Never falls back to an unrelated focused window, and refuses with `ambiguous_window` whenever multiple windows
/// of the same PID share the same title or cannot be uniquely disambiguated.
fn match_window_for_frame(
    windows: &[WindowInfo],
    pid: u32,
    frame_title: &str,
    strict: bool,
) -> Result<Option<WindowInfo>, Failure> {
    let by_pid: Vec<&WindowInfo> = windows.iter().filter(|w| w.pid == Some(pid)).collect();
    if by_pid.is_empty() {
        return Ok(None);
    }
    if !frame_title.is_empty() {
        let exact: Vec<&WindowInfo> = by_pid.iter().copied().filter(|w| w.title.as_deref() == Some(frame_title)).collect();
        if exact.len() == 1 {
            return Ok(Some(exact[0].clone()));
        }
        if exact.len() > 1 {
            return Err(Failure::new(
                "ambiguous_window",
                "multiple windows of the same application share the same title",
            ));
        }
    }
    if by_pid.len() == 1 {
        return Ok(Some(by_pid[0].clone()));
    }
    if !strict && !frame_title.is_empty() {
        let partial: Vec<&WindowInfo> = by_pid
            .iter()
            .copied()
            .filter(|w| w.title.as_deref().is_some_and(|t| !t.is_empty() && (t.contains(frame_title) || frame_title.contains(t))))
            .collect();
        if partial.len() == 1 {
            return Ok(Some(partial[0].clone()));
        }
    }
    // A frame named like none of the windows, and the one window without a title (a GTK question, see `bind_frame`).
    let untitled: Vec<&WindowInfo> = by_pid.iter().copied().filter(|w| w.title.as_deref().unwrap_or("").is_empty()).collect();
    if !strict && untitled.len() == 1 && !by_pid.iter().any(|w| w.title.as_deref() == Some(frame_title)) {
        return Ok(Some(untitled[0].clone()));
    }
    Err(Failure::new(
        "ambiguous_window",
        "multiple windows belong to this application without a unique title match",
    ))
}

/// One step observed while walking from the focused element up to the active window frame.
#[derive(Debug, Clone)]
struct AncestorStep {
    bus: String,
    path: String,
    role: String,
    document_url: Option<String>,
}

/// Fail-closed validation of an ancestor walk from the focused element to `(expected_frame_bus, expected_frame_path)`.
/// Rejects broken parent chains, cycles, wrong frames, and any document ancestor lacking a verifiable URL.
/// Returns `(document_urls, outermost_document_id)`.
fn validate_ancestor_chain(
    steps: &[AncestorStep],
    expected_frame: (&str, &str),
    reached_frame: bool,
) -> Result<(Vec<String>, Option<String>), Failure> {
    if !reached_frame || steps.is_empty() {
        return Err(Failure::new(
            "domain_mismatch",
            "incomplete accessibility ancestor chain: could not verify containment up to the active window frame",
        ));
    }
    let last = steps.last().expect("non-empty");
    if (last.bus.as_str(), last.path.as_str()) != expected_frame {
        return Err(Failure::new(
            "domain_mismatch",
            "focused element is not anchored to the active window frame",
        ));
    }
    let mut urls = Vec::new();
    let mut top_doc_id: Option<String> = None;
    let mut saw_document = false;
    for (idx, step) in steps.iter().enumerate() {
        if is_document_role(&step.role) {
            saw_document = true;
            top_doc_id = Some(encode_id(&step.bus, &step.path));
            let Some(url) = step.document_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                return Err(Failure::new(
                    "domain_mismatch",
                    "a containing browser document has no verifiable URL",
                ));
            };
            if !urls.iter().any(|u| u == url) {
                urls.push(url.to_string());
            }
        } else if idx == 0
            && let Some(url) = step.document_url.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && !urls.iter().any(|u| u == url)
        {
            urls.push(url.to_string());
        }
    }
    // An element outside any document ancestor (e.g. browser address bar or non-browser widget) has no document URLs.
    if !saw_document {
        urls.clear();
        top_doc_id = None;
    }
    Ok((urls, top_doc_id))
}

/// Walks upward from `(ebus, epath)` to `(fbus, fpath)`, verifying every ancestor node belongs to this session and
/// collecting every containing document URL and the outermost document ID.
async fn walk_ancestors_to_frame(
    a11y: &mut SessionA11y,
    ebus: &str,
    epath: &str,
    fbus: &str,
    fpath: &str,
    role0: &str,
    ifaces0: &[String],
) -> Result<(Vec<String>, Option<String>, Option<String>), Failure> {
    let mut chain: Vec<AncestorStep> = Vec::new();
    let mut parent_seen: HashSet<(String, String)> = HashSet::new();
    let mut cur_bus = ebus.to_string();
    let mut cur_path = epath.to_string();
    let mut reached_frame = false;

    for step in 0..MAX_DEPTH_LIMIT {
        if a11y.is_expired() {
            return Err(Failure::new("timeout", "timed out walking accessibility ancestors to verify domain"));
        }
        if !parent_seen.insert((cur_bus.clone(), cur_path.clone())) {
            return Err(Failure::new("domain_mismatch", "cycle detected in accessibility ancestor chain"));
        }
        if a11y.session_pid_for_bus(&cur_bus).await.is_none() {
            return Err(Failure::new("domain_mismatch", "ancestor node does not belong to this session"));
        }
        let cur_role = if step == 0 {
            role0.to_string()
        } else {
            let Some(r) = a11y.get_role_name(&cur_bus, &cur_path).await else {
                return Err(Failure::new("domain_mismatch", "could not read ancestor role in accessibility tree"));
            };
            r
        };
        let is_doc = is_document_role(&cur_role);
        let doc_url = if is_doc || step == 0 {
            let cur_ifaces = if step == 0 {
                ifaces0.to_vec()
            } else {
                let Some(ifs) = a11y.get_interfaces_strict(&cur_bus, &cur_path).await else {
                    return Err(Failure::new("domain_mismatch", "could not read interfaces of containing document"));
                };
                ifs
            };
            if cur_ifaces.iter().any(|i| i == IFACE_DOCUMENT) {
                a11y.get_document_url(&cur_bus, &cur_path).await
            } else {
                None
            }
        } else {
            None
        };

        let at_frame = cur_bus == fbus && cur_path == fpath;
        chain.push(AncestorStep {
            bus: cur_bus.clone(),
            path: cur_path.clone(),
            role: cur_role,
            document_url: doc_url,
        });
        if at_frame {
            reached_frame = true;
            break;
        }
        let Some((pbus, ppath)) = a11y.get_parent(&cur_bus, &cur_path).await else {
            return Err(Failure::new(
                "domain_mismatch",
                "incomplete accessibility ancestor chain: could not read Parent up to the window frame",
            ));
        };
        if ppath == ATSPI_NULL_PATH || ppath == REGISTRY_ROOT {
            return Err(Failure::new(
                "domain_mismatch",
                "incomplete accessibility ancestor chain: reached null/root before the active window frame",
            ));
        }
        cur_bus = pbus;
        cur_path = ppath;
    }

    let (urls, top_doc_id) = validate_ancestor_chain(&chain, (fbus, fpath), reached_frame)?;
    // The step after the outermost document.
    let at = chain.iter().rposition(|step| is_document_role(&step.role));
    let holder = at.and_then(|i| chain.get(i + 1)).map(|step| encode_id(&step.bus, &step.path));
    Ok((urls, top_doc_id, holder))
}

/// AT-SPI verifier kept open while a secret is typed one character at a time: before the first character and after
/// each one it checks the compositor's focus, that the same element still has the focus, every document it is in up to
/// the window's frame, and how many characters the element has (so that each character is seen to arrive in it).
pub struct SecretVerifier {
    a11y: SessionA11y,
    window_id: u64,
    frame_bus: String,
    frame_path: String,
    elem_bus: String,
    elem_path: String,
}

impl SecretVerifier {
    /// Looks at the focused window from scratch: its frame (bound to it beyond doubt), the focused element in it, and
    /// every document that element is in.
    pub fn open(session: &str, expected_window_id: u64) -> Result<(SecretVerifier, FocusedDocument), Failure> {
        zbus::block_on(async {
            let mut a11y = SessionA11y::connect_with_budget(session, true, VERIFY_DEADLINE, VERIFY_CALL_TIMEOUT).await?;
            let window = a11y.target_window(None)?;
            if window.id != expected_window_id {
                return Err(Failure::new("focus_changed", "another window has the focus now"));
            }
            let Some((fbus, fpath)) = a11y.secret_frame(&window).await? else {
                return Err(Failure::new("a11y_unavailable", "the focused window has no accessibility tree"));
            };
            let mut visited = 0usize;
            let mut seen = HashSet::new();
            let focused = find_focused_node(&a11y, &fbus, &fpath, 0, &mut visited, &mut seen).await;
            if a11y.is_expired() {
                return Err(Failure::new("timeout", "timed out looking for the focused element"));
            }
            let Some((ebus, epath)) = focused else {
                return Err(Failure::new("not_focused", "no element of the focused window has the focus"));
            };
            let focus_serial = a11y.focus_serial;
            let doc = describe_focused(&mut a11y, (&ebus, &epath), (&fbus, &fpath), focus_serial).await?;
            let verifier = SecretVerifier {
                a11y,
                window_id: expected_window_id,
                frame_bus: fbus,
                frame_path: fpath,
                elem_bus: ebus,
                elem_path: epath,
            };
            Ok((verifier, doc))
        })
    }

    /// Looks again at the same element: the compositor's status (`user_in_control`, focused window, `focus_serial`, read
    /// first, so that a change while AT-SPI is asked makes ri3 refuse the next character), that the element still has
    /// the focus, and every document it is in.
    pub fn reverify(&mut self, session: &str) -> Result<FocusedDocument, Failure> {
        let status = to_session(session, json!({ "action": "status" }))?;
        if status["success"] != true {
            let code = status["code"].as_str().unwrap_or("failed");
            return Err(Failure::new(static_code(code), "session status check failed"));
        }
        if status["user_in_control"] == true {
            return Err(Failure::new("user_in_control", "the user is in control of the session"));
        }
        if status["focused"]["id"].as_u64() != Some(self.window_id) {
            return Err(Failure::new("focus_changed", "another window has the focus now"));
        }
        let focus_serial = status["focus_serial"].as_u64();
        self.a11y.deadline = Instant::now() + VERIFY_DEADLINE;
        let element = (self.elem_bus.as_str(), self.elem_path.as_str());
        let frame = (self.frame_bus.as_str(), self.frame_path.as_str());
        zbus::block_on(describe_focused(&mut self.a11y, element, frame, focus_serial))
    }

    /// How many characters the element has. Nothing of the text is read, also not in a password field.
    pub fn char_count(&mut self) -> Option<i32> {
        self.a11y.deadline = Instant::now() + VERIFY_DEADLINE;
        zbus::block_on(self.a11y.get_character_count(&self.elem_bus, &self.elem_path))
    }
}

/// What a focused element is: editable, a password field, and the URLs of all documents it is in, up to the window's
/// frame. Fails if it no longer has the focus or the chain of its parents does not end at the frame.
async fn describe_focused(
    a11y: &mut SessionA11y,
    (ebus, epath): (&str, &str),
    (fbus, fpath): (&str, &str),
    focus_serial: Option<u64>,
) -> Result<FocusedDocument, Failure> {
    let Some(states) = a11y.get_states_strict(ebus, epath).await else {
        return Err(Failure::new("not_focused", "the focused element is gone"));
    };
    if states.is_defunct() || !states.is_focused() {
        return Err(Failure::new("not_focused", "the element no longer has the focus"));
    }
    let Some(role) = a11y.get_role_name(ebus, epath).await else {
        return Err(Failure::new("a11y_unavailable", "could not read the role of the focused element"));
    };
    let Some(ifaces) = a11y.get_interfaces_strict(ebus, epath).await else {
        return Err(Failure::new("a11y_unavailable", "could not read the interfaces of the focused element"));
    };
    let editable = (states.is_editable() || ifaces.iter().any(|i| i == IFACE_EDITABLE_TEXT) || is_editable_role(&role))
        && !states.has(STATE_READ_ONLY);
    let password = role == "password text";
    let (urls, top_doc_id, holder) = walk_ancestors_to_frame(a11y, ebus, epath, fbus, fpath, &role, &ifaces).await?;
    Ok(FocusedDocument {
        element_id: encode_id(ebus, epath),
        top_document_id: top_doc_id,
        top_document_holder: holder,
        editable,
        password,
        document_urls: urls,
        focus_serial,
    })
}

/// Checks a window `expect_window` names, as far as AT-SPI tells: it shows no web page (a browser needs `expect_domain`),
/// and with `expect_password` its focused element is a password field. An app without an accessibility tree (a terminal)
/// passes unless a password field is expected; one whose tree cannot be bound to the window beyond doubt does not.
pub fn verify_non_browser_window_a11y(session: &str, window_id: u64, expect_password: bool) -> Result<(), Failure> {
    zbus::block_on(async {
        let mut a11y = match SessionA11y::connect_with_budget(session, true, VERIFY_DEADLINE, VERIFY_CALL_TIMEOUT).await {
            Ok(a) => a,
            Err(err) if expect_password || err.code == "user_in_control" => return Err(err),
            // A session without an accessibility bus: the app id was checked against browsers.
            Err(_) => return Ok(()),
        };
        let window = a11y.target_window(Some(window_id))?;
        let Some((fbus, fpath)) = a11y.secret_frame(&window).await? else {
            if expect_password {
                return Err(Failure::new("a11y_unavailable", "the window has no accessibility tree to find a password field"));
            }
            return Ok(());
        };
        let mut visited = 0usize;
        let mut seen = HashSet::new();
        // Only a search that saw all of the window says there is no web page in it.
        match find_top_document(&a11y, &fbus, &fpath, 0, &mut visited, &mut seen).await {
            Scan::Absent => {}
            Scan::Found(_) => {
                return Err(Failure::new("invalid_params", "expect_window cannot be used for a web page; use expect_domain or expect_url"));
            }
            Scan::Unknown => {
                return Err(Failure::new("a11y_unavailable", "the window's accessibility tree could not be searched in full"));
            }
        }
        if expect_password {
            let mut fvisited = 0usize;
            let mut fseen = HashSet::new();
            let Some((ebus, epath)) = find_focused_node(&a11y, &fbus, &fpath, 0, &mut fvisited, &mut fseen).await else {
                return Err(Failure::new("not_focused", "no element of the window has the focus"));
            };
            let role = a11y.get_role_name(&ebus, &epath).await;
            let states = a11y.get_states_strict(&ebus, &epath).await;
            let is_password = role.as_deref() == Some("password text")
                && states.is_some_and(|st| st.is_focused() && !st.is_defunct() && !st.has(STATE_READ_ONLY));
            if !is_password {
                return Err(Failure::new("not_password_field", "the focused element is not a password field"));
            }
        }
        Ok(())
    })
}

/// How `set_text`, and Return right after `type` or `set_text`, check what a text field shows (`verify`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Verify {
    /// Exactly the text (default): `12,34` is not `1234`, nor `!?!` an empty field.
    #[default]
    Exact,
    /// The text as a field that formats it shows it: see [`formatted_as`].
    Formatted,
    /// Not at all (`verify: false`).
    Off,
}

impl Verify {
    /// `verify` of `set_text` or `type`: `true` or `"exact"` (default), `"formatted"`, `false`.
    pub fn from_param(value: &Value) -> Result<Verify, String> {
        match value {
            Value::Null | Value::Bool(true) => Ok(Verify::Exact),
            Value::Bool(false) => Ok(Verify::Off),
            Value::String(s) if s == "exact" => Ok(Verify::Exact),
            Value::String(s) if s == "formatted" => Ok(Verify::Formatted),
            _ => Err("verify must be true or \"exact\" (default), \"formatted\" or false".into()),
        }
    }
}

/// How a check of a text field came out: `verified` in the replies of `set_text`, and of `type` or `key` that pressed
/// Return after text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verified {
    /// It showed exactly what it had to (the address bar maybe with a suggestion it completed after it, selected).
    Exact,
    /// It showed it formatted (`verify: "formatted"`).
    Formatted,
    /// What the field had before the text is not known (the focus came to it while typing): it contains the text.
    Contains,
    /// Its text could not be read, or there was no browser text field to read: not checked.
    Unreadable,
    /// `verify: false`.
    Skipped,
}

impl Verified {
    pub fn as_str(self) -> &'static str {
        match self {
            Verified::Exact => "exact",
            Verified::Formatted => "formatted",
            Verified::Contains => "contains",
            Verified::Unreadable => "unreadable",
            Verified::Skipped => "skipped",
        }
    }
}

/// Whether `ch` may stand anywhere in a field's text that formats what it takes: spaces and brackets.
fn formatting_anywhere(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '(' | ')')
}

/// Whether `ch` may stand between two letters or digits of such a field: a separator of groups (`-` in a phone number,
/// `/` in a date, `.` or `,` of thousands, `:` of a time). Never before the first or after the last, where it would make
/// a sign (`-1234`) or a fraction.
fn formatting_between(ch: char) -> bool {
    matches!(ch, '-' | '.' | ',' | '/' | ':' | '\'' | '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}')
}

/// Whether two characters are the same but for case (a field that makes a code upper case).
fn same_letter(a: char, b: char) -> bool {
    a == b || (a.is_alphabetic() && b.is_alphabetic() && a.to_lowercase().eq(b.to_lowercase()))
}

/// Whether a text field that formats what it takes (`verify: "formatted"`) shows `text` as `shown`: every character of
/// `text` is there, in its order (letters maybe in another case), and the field added only spaces and brackets, and
/// separators between letters or digits. So `(123) 456-7890` shows `1234567890` and `4111 1111 1111 1111`
/// `4111111111111111`, while `1234` shows neither `12,34` nor `-12` (a separator or a sign the field dropped), and no
/// field shows what it did not take (`!?!`, a character past `maxlength`).
fn formatted_as(shown: &str, text: &str) -> bool {
    let shown: Vec<char> = shown.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let first = shown.iter().position(|c| c.is_alphanumeric());
    let last = shown.iter().rposition(|c| c.is_alphanumeric());
    let mut next = 0;
    for (at, &ch) in shown.iter().enumerate() {
        if next < text.len() && same_letter(ch, text[next]) {
            next += 1;
            continue;
        }
        let inside = first.is_some_and(|f| f < at) && last.is_some_and(|l| at < l);
        if !(formatting_anywhere(ch) || (inside && formatting_between(ch))) {
            return false;
        }
    }
    next == text.len()
}

/// Whether a text field's `text` contains `typed`, where nothing is known about what it had before: exactly, or with
/// `verify: "formatted"` formatted (see [`formatted_as`]) in a run of it that begins and ends with a letter or digit.
fn shows_typed(text: &str, typed: &str, verify: Verify) -> Option<Verified> {
    if text.contains(typed) {
        return Some(Verified::Contains);
    }
    // Runs are looked for in short texts only: a field's text in a form, not an editor's.
    const RUNS_IN: usize = 1000;
    if verify != Verify::Formatted || typed.is_empty() || text.len() > RUNS_IN {
        return None;
    }
    let starts = text.char_indices().filter(|(_, c)| c.is_alphanumeric()).map(|(at, _)| at);
    let ends: Vec<usize> = text.char_indices().filter(|(_, c)| c.is_alphanumeric()).map(|(at, c)| at + c.len_utf8()).collect();
    for start in starts {
        if ends.iter().filter(|&&end| end > start).any(|&end| formatted_as(&text[start..end], typed)) {
            return Some(Verified::Formatted);
        }
    }
    None
}

/// What a text field has to show before Return submits it (see `actions::submit_guard`): its whole text, as it was
/// before the text was typed with that put in place of its selection, or as `set_text` set it.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldExpectation {
    /// The field, as AT-SPI bus name and object path: in another field nothing is known about the text before.
    pub element: (String, String),
    pub value: String,
    /// Where the text cursor is then, in characters.
    pub caret: usize,
    /// How it is checked: that of the `type` or `set_text` that made it.
    pub verify: Verify,
    /// What it had before the text was typed, where known: once it has something else and stays so, it took the keys.
    pub before: Option<String>,
}

impl FieldExpectation {
    /// The field once it took `typed` (without line ends or tabs) after this, checked as `verify` says.
    pub fn then(&self, typed: &str, verify: Verify) -> FieldExpectation {
        let mut value: Vec<char> = self.value.chars().collect();
        let caret = self.caret.min(value.len());
        value.splice(caret..caret, typed.chars());
        FieldExpectation {
            element: self.element.clone(),
            value: value.into_iter().collect(),
            caret: caret + typed.chars().count(),
            verify,
            before: self.before.clone(),
        }
    }
}

/// A browser's text field with the focus, before something is typed into it: with nothing typed yet, it is what it
/// has, with the text cursor where the selection starts (typing replaces the selection).
pub struct FieldSnapshot {
    expectation: FieldExpectation,
    selected: usize,
}

impl FieldSnapshot {
    /// The field once it took `typed` (without line ends or tabs), checked as `verify` says.
    pub fn typed(&self, typed: &str, verify: Verify) -> FieldExpectation {
        let mut value: Vec<char> = self.expectation.value.chars().collect();
        let start = self.expectation.caret.min(value.len());
        let end = (start + self.selected).min(value.len());
        value.splice(start..end, typed.chars());
        FieldExpectation {
            element: self.expectation.element.clone(),
            value: value.into_iter().collect(),
            caret: start + typed.chars().count(),
            verify,
            before: Some(self.expectation.value.clone()),
        }
    }
}

/// How a text field that has `text` (and maybe a selection in it) shows `expected`, if it does: exactly; in the
/// browser's own address bar (`own_control`, outside any page) exactly with a suggestion it completed after it,
/// selected, which Return takes as it would for a person; or with `verify: "formatted"` formatted (see
/// [`formatted_as`]). Round 7 took letters and digits alone, so `1234` passed for `12,34`, `2750` for `-27.50` and an
/// empty field for `!?!`.
fn shows_expected(
    text: &str,
    selection: Option<(usize, usize)>,
    expected: &FieldExpectation,
    own_control: bool,
) -> Option<Verified> {
    if text == expected.value {
        return Some(Verified::Exact);
    }
    let length = expected.value.chars().count();
    if own_control
        && let Some((start, end)) = selection
        && start == length
        && start < end
        && end == text.chars().count()
        && text.chars().take(start).eq(expected.value.chars())
    {
        return Some(Verified::Exact);
    }
    (expected.verify == Verify::Formatted && formatted_as(text, &expected.value)).then_some(Verified::Formatted)
}

/// The text of a text field, and its selection: `None` if it has none or it cannot be told (see
/// [`BrowserFieldBaseline::unsure_selection`]). `None` for a text too large to read.
async fn field_text(a11y: &SessionA11y, bus: &str, path: &str) -> Option<(String, Option<(usize, usize)>)> {
    let count = a11y.get_character_count(bus, path).await?;
    if !(0..=MAX_REPLY as i32).contains(&count) {
        return None;
    }
    let text: String = a11y.call(bus, path, IFACE_TEXT, "GetText", &(0i32, count)).await?;
    let text = text.replace('\u{fffc}', "");
    let selection = a11y.text_selection(bus, path).await.filter(|(start, end)| start < end);
    let selection = selection.filter(|_| !text.chars().any(|c| u32::from(c) > 0xFFFF));
    Some((text, selection))
}

/// The browser's text field with the focus, before typing into it (see [`FieldSnapshot`]). `None` where Return after
/// typing is not checked (see [`browser_field_shows`]), or where what it has cannot be read for sure: a selection in a
/// text with characters beyond U+FFFF, whose ends Chromium gives wrongly.
pub fn browser_field_snapshot(session: &str) -> Option<FieldSnapshot> {
    zbus::block_on(async {
        let mut a11y = SessionA11y::connect_with_budget(session, false, VERIFY_DEADLINE, CALL_TIMEOUT).await.ok()?;
        let (_, bus, path) = browser_text_field(&mut a11y).await?;
        let count = a11y.get_character_count(&bus, &path).await?;
        if !(0..=MAX_REPLY as i32).contains(&count) {
            return None;
        }
        let text: String = a11y.call(&bus, &path, IFACE_TEXT, "GetText", &(0i32, count)).await?;
        let text = text.replace('\u{fffc}', "");
        let (start, end) = a11y.text_selection(&bus, &path).await?;
        if start < end && text.chars().any(|c| u32::from(c) > 0xFFFF) {
            return None;
        }
        Some(FieldSnapshot {
            expectation: FieldExpectation { element: (bus, path), value: text, caret: start, verify: Verify::Exact, before: None },
            selected: end.saturating_sub(start),
        })
    })
}

/// After a shortcut into a browser's address bar: waits until that has the focus, at most `patience`. A quiet browser
/// may not have acted on the shortcut yet, and text typed then goes into its page. Whether it came is checked before
/// Return (see [`browser_field_shows`]).
pub fn wait_for_address_bar(session: &str, patience: Duration) {
    zbus::block_on(async {
        let budget = patience + VERIFY_DEADLINE;
        let Ok(mut a11y) = SessionA11y::connect_with_budget(session, false, budget, CALL_TIMEOUT).await else { return };
        let Some(window) = a11y.windows.iter().find(|w| w.focused).cloned() else { return };
        if !crate::domain::is_browser_app_id(window.app_id.as_deref()) {
            return;
        }
        let Ok(Some((bus, path, _))) = a11y.frame_for_window(&window).await else { return };
        let until = Instant::now() + patience;
        while !browser_focus(&a11y, &bus, &path).await.is_some_and(|(.., own_control)| own_control) && Instant::now() < until {
            std::thread::sleep(WAIT_POLL);
        }
    })
}

/// The window with the focus if it is a browser's (and no secret was typed into it), and its text field with the focus
/// (not a password field).
async fn browser_text_field(a11y: &mut SessionA11y) -> Option<(WindowInfo, String, String)> {
    let window = a11y.windows.iter().find(|w| w.focused).cloned()?;
    if !crate::domain::is_browser_app_id(window.app_id.as_deref())
        || !a11y.guards_of(&window).is_empty()
        || !guards_of(&a11y.retired, &a11y.windows, window.id).is_empty()
    {
        return None;
    }
    let Ok(Some((fbus, fpath, _))) = a11y.frame_for_window(&window).await else { return None };
    let (bus, path, _) = browser_focus(a11y, &fbus, &fpath).await?;
    let role = a11y.get_role_name(&bus, &path).await.unwrap_or_default();
    let states = a11y.get_states(&bus, &path).await;
    let ifaces = a11y.get_interfaces(&bus, &path).await;
    let field = (states.is_editable() || is_editable_role(&role)) && ifaces.iter().any(|i| i == IFACE_TEXT);
    (field && role != "password text").then_some((window, bus, path))
}

/// The element with the keyboard focus in a browser's window: one of its own controls (the address bar) before one in
/// its page, as the page keeps the state `focused` on its field while the address bar has the focus. `true` with one of
/// its own controls.
async fn browser_focus(a11y: &SessionA11y, bus: &str, path: &str) -> Option<(String, String, bool)> {
    let mut stack = vec![(bus.to_string(), path.to_string(), 0usize)];
    let mut documents = Vec::new();
    let mut visited = 0usize;
    while let Some((bus, path, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_VISITED || depth > MAX_DEPTH_LIMIT || a11y.is_expired() {
            return None;
        }
        let states = a11y.get_states(&bus, &path).await;
        if states.is_defunct() || (depth > 0 && !states.is_visible()) {
            continue;
        }
        if depth > 0 && states.is_focused() {
            return Some((bus, path, true));
        }
        if a11y.get_role_name(&bus, &path).await.is_some_and(|r| is_document_role(&r)) {
            documents.push((bus, path));
            continue;
        }
        for (cbus, cpath) in a11y.get_children(&bus, &path).await.into_iter().rev() {
            stack.push((cbus, cpath, depth + 1));
        }
    }
    for (dbus, dpath) in documents {
        let mut seen = HashSet::new();
        let mut visited = 0usize;
        if let Some((bus, path)) = find_focused_node(a11y, &dbus, &dpath, 1, &mut visited, &mut seen).await {
            return Some((bus, path, false));
        }
        if a11y.get_states(&dbus, &dpath).await.is_focused() {
            return Some((dbus, dpath, false));
        }
    }
    None
}

/// Before Return right after typing into a browser (see `actions::submit_guard`): waits until the text field with the
/// focus shows `typed`, at most `patience`, and says how (see [`Verified`]). Where what the field has to show is known
/// (`expected`: what it had before with `typed` in place of its selection, or what `set_text` set), it has to show that
/// as its `verify` says (see [`shows_expected`]; round 6: a full field with `maxlength` that dropped `123` still
/// contained `123`, and Return submitted it), else it has to contain what was typed, as `verify` says. Fails with
/// `text_unconfirmed` if it does not: the keys went elsewhere, or the field did not take all of them or changed them,
/// and Return would submit what the field has. Does not look (`None`) where the focus is not in a browser, and does not
/// read (`Verified::Unreadable`, and does not fail) where it is not in a text field (keys a page takes itself), in a
/// password field, in a window a secret was typed into, or without an accessibility tree. `address_bar`: the text came
/// right after a shortcut into the address bar, so that no text field with the focus is a failure too: the browser did
/// not act on the shortcut, and the text went nowhere.
pub fn browser_field_shows(
    session: &str,
    typed: &str,
    expected: Option<&FieldExpectation>,
    verify: Verify,
    address_bar: bool,
    patience: Duration,
) -> Result<Option<Verified>, Failure> {
    zbus::block_on(async {
        let unread = Ok(Some(Verified::Unreadable));
        let Ok(mut a11y) = SessionA11y::connect_with_budget(session, false, patience + VERIFY_DEADLINE, CALL_TIMEOUT).await
        else {
            return unread;
        };
        let Some(window) = a11y.windows.iter().find(|w| w.focused).cloned() else { return unread };
        if !crate::domain::is_browser_app_id(window.app_id.as_deref()) {
            return Ok(None);
        }
        if !a11y.guards_of(&window).is_empty()
            || !guards_of(&a11y.retired, &a11y.windows, window.id).is_empty()
        {
            return unread;
        }
        let Ok(Some((fbus, fpath, _))) = a11y.frame_for_window(&window).await else { return unread };
        let until = Instant::now() + patience;
        // A field that gets the focus a moment later (the address bar after Ctrl+L) counts too.
        let field_grace = Instant::now() + Duration::from_millis(if address_bar { 1000 } else { 150 });
        let mut seen: Option<String> = None;
        // Since when the field has had the same text, other than what it had before the keys: it took them then.
        let mut still: Option<(String, Instant)> = None;
        loop {
            if let Some((bus, path, own_control)) = browser_focus(&a11y, &fbus, &fpath).await {
                let role = a11y.get_role_name(&bus, &path).await.unwrap_or_default();
                if role == "password text" {
                    return unread;
                }
                let states = a11y.get_states(&bus, &path).await;
                let ifaces = a11y.get_interfaces(&bus, &path).await;
                let field = (states.is_editable() || is_editable_role(&role)) && ifaces.iter().any(|i| i == IFACE_TEXT);
                if field {
                    // A text too large to read (or no answer) cannot be checked: Return goes as before.
                    let Some((text, selection)) = field_text(&a11y, &bus, &path).await else { return unread };
                    // What was known before is of that field only.
                    let known = expected.filter(|e| e.element == (bus.clone(), path.clone()));
                    let shows = match known {
                        Some(expected) => shows_expected(&text, selection, expected, own_control),
                        None => shows_typed(&text, typed, verify),
                    };
                    if let Some(verified) = shows {
                        return Ok(Some(verified));
                    }
                    let changed = known.and_then(|e| e.before.as_deref()).is_some_and(|before| before != text);
                    still = match still {
                        Some((same, since)) if changed && same == text => Some((same, since)),
                        _ if changed => Some((text.clone(), Instant::now())),
                        _ => None,
                    };
                    if still.as_ref().is_some_and(|(_, since)| since.elapsed() >= RETURN_STILL) {
                        seen = Some(text);
                        break;
                    }
                    seen = Some(text);
                }
            }
            let now = Instant::now();
            if (seen.is_none() && now >= field_grace) || now >= until {
                break;
            }
            std::thread::sleep(WAIT_POLL);
        }
        let Some(text) = seen else {
            if !address_bar {
                return unread;
            }
            return Err(Failure::new(
                "text_unconfirmed",
                "Return was not pressed: after a shortcut into the address bar no text field of the browser has the \
                 focus, so it did not act on the shortcut (or its page took it), and the text went elsewhere or nowhere; \
                 look with a screenshot, click into the address bar and type it again, or use verify: false where the \
                 page takes these keys itself",
            ));
        };
        Err(Failure::new(
            "text_unconfirmed",
            format!(
                "Return was not pressed: the browser's text field with the focus did not show {} what was typed or set{}, \
                 so the keys went elsewhere (after a shortcut like Ctrl+L, maybe into the page), or the field did not take \
                 all of it (maxlength, digits only, a page that drops or stops keys) or changed it; look with elements or a \
                 screenshot, and type it again as the field takes it{}",
                if verify == Verify::Formatted { "even formatted" } else { "exactly" },
                field_shows(&text),
                if verify == Verify::Formatted { "" } else { ", or with verify: \"formatted\" for a field that formats it (a phone number)" },
            ),
        ))
    })
}

/// How long a field that took keys (it has something else than before them) may show something else than expected
/// before Return is refused, and not wait out its whole patience: Chromium's renderer takes the keys of a text within
/// milliseconds of each other.
const RETURN_STILL: Duration = Duration::from_millis(400);

/// ` (it shows "…")` for a failure, where that is short (a field of a form).
fn field_shows(text: &str) -> String {
    const SHOWN: usize = 80;
    if text.chars().count() <= SHOWN { format!(" (it shows {text:?})") } else { String::new() }
}

const SECRET_PROTECTED: &str = "the window a secret was typed into may still show it, so its text is not given out, and \
    pictures cover it. That ends once its page was replaced by another one (not only changed), or the window closed; \
    else use unlock_screenshots when you are sure the secret is not shown";

/// Refuses while a page a secret was typed into may still be shown in `window`.
async fn check_pages_gone(a11y: &mut SessionA11y, session: &str, window: &WindowInfo) -> Result<(), Failure> {
    for guard in &a11y.guards_of(window) {
        if !page_gone(a11y, guard).await {
            return Err(Failure::new("secret_protected", SECRET_PROTECTED));
        }
    }
    let retired = guards_of(&a11y.retired, &a11y.windows, window.id);
    let seen = check_retired(a11y, session, &retired).await?;
    if seen.len() < retired.len() || seen.iter().any(|(_, state)| *state != Retired::Hidden) {
        return Err(Failure::new("secret_protected", SECRET_PROTECTED));
    }
    Ok(())
}

/// Whether a page whose guard ri3 lifted is shown again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retired {
    /// Its field or its document is part of the app's tree again: a browser brought it back from its cache.
    Shown,
    Hidden,
    /// Both are gone for good: the app says there are no such objects.
    Gone,
    Unclear,
}

async fn page_back(a11y: &SessionA11y, guard: &Guard) -> Retired {
    let mut gone = 0;
    for id in [guard.element.as_deref(), guard.doc.as_deref()] {
        let Some((bus, path)) = id.and_then(decode_id) else { return Retired::Unclear };
        match a11y.ask::<_, Vec<u32>>(&bus, &path, IFACE_ACCESSIBLE, "GetState", &()).await {
            Ok(None) => gone += 1,
            Err(Unclear) => return Retired::Unclear,
            Ok(Some(_)) => match a11y.attached(&bus, &path).await {
                Some(true) => return Retired::Shown,
                Some(false) => {}
                None => return Retired::Unclear,
            },
        }
    }
    if gone == 2 { Retired::Gone } else { Retired::Hidden }
}

/// Looks at pages whose guards were lifted: forgets those gone for good, and puts the guard back up for those back in
/// the tree. Returns the others, as seen.
async fn check_retired(a11y: &SessionA11y, session: &str, retired: &[Guard]) -> Result<Vec<(u64, Retired)>, Failure> {
    let mut seen = Vec::new();
    for guard in retired {
        seen.push((guard.serial, page_back(a11y, guard).await));
    }
    let with = |state: Retired| seen.iter().filter(|(_, s)| *s == state).map(|(serial, _)| *serial).collect::<Vec<u64>>();
    let (gone, back) = (with(Retired::Gone), with(Retired::Shown));
    if !gone.is_empty() {
        to_session(session, json!({ "action": "secret_guard_forget", "serials": gone }))?;
    }
    if !back.is_empty() {
        to_session(session, json!({ "action": "secret_guard_rearm", "serials": back }))?;
    }
    seen.retain(|(_, state)| matches!(state, Retired::Hidden | Retired::Unclear));
    Ok(seen)
}

/// What a picture may show, as an AT-SPI look sees it now.
#[derive(Debug, Default)]
pub struct Look {
    /// Guards whose pages are gone: their windows may be shown.
    pub gone: Vec<u64>,
    /// Lifted guards whose pages are still away: their windows may be shown too.
    pub away: Vec<u64>,
    /// The keyboard focus as ri3 told before the look; a picture shows the windows only if it is still so.
    pub focus_serial: Option<u64>,
    /// How often the picture had changed when ri3 told that: what the look saw holds while it is the same, for ri3 to
    /// keep (`secret_looked`, see [`Look::release`]).
    pub drawn: Option<u64>,
    /// It ran out of time (an app did not answer in time): a look in the background may see more.
    pub cut_short: bool,
}

impl Look {
    /// The `release` of a request that shows what this look saw gone or still away (see `actions::released_picture`).
    pub fn release(&self) -> Value {
        json!({ "serials": self.gone, "retired": self.away, "focus_serial": self.focus_serial, "drawn": self.drawn })
    }
}

/// Looks, within `budget`, at the pages of the windows secrets were typed into: which are gone (see [`page_gone`]),
/// and which lifted ones are still away; one that came back gets its guard back. Whatever it cannot tell in time, or at
/// all, counts as shown.
pub fn look(session: &str, budget: Duration) -> Result<Look, Failure> {
    zbus::block_on(async {
        let mut a11y = match SessionA11y::connect_to(session, false, budget, budget, false).await {
            Ok(a11y) => a11y,
            Err(err) if matches!(err.code, "no_session" | "no_ri3") => return Err(err),
            Err(_) => return Ok(Look { cut_short: true, ..Look::default() }),
        };
        let mut gone = Vec::new();
        for guard in a11y.guards.clone() {
            if guard.doc.is_some() && page_gone(&mut a11y, &guard).await {
                gone.push(guard.serial);
            }
        }
        let retired = a11y.retired.clone();
        let seen = check_retired(&a11y, session, &retired).await?;
        let away = seen.iter().filter(|(_, state)| *state == Retired::Hidden).map(|(serial, _)| *serial).collect();
        Ok(Look { gone, away, focus_serial: a11y.focus_serial, drawn: a11y.drawn, cut_short: a11y.is_expired() })
    })
}

/// Looks without hurry, twice, and lifts the guards whose pages were gone both times; runs in the background when a
/// picture's look ran out of time (`ri3-agent verify-secret-pages`), so that the next picture shows those windows.
pub fn verify_pages(session: &str) -> Result<(), Failure> {
    let first = look(session, VERIFY_DEADLINE);
    let second = look(session, VERIFY_DEADLINE);
    let result = match (first, second) {
        (Ok(first), Ok(second)) => {
            let lifted: Vec<u64> = first.gone.into_iter().filter(|serial| second.gone.contains(serial)).collect();
            if lifted.is_empty() {
                Ok(())
            } else {
                to_session(session, json!({ "action": "secret_guard_lift", "serials": lifted })).map(drop)
            }
        }
        (Err(err), _) | (_, Err(err)) => Err(err),
    };
    let _ = to_session(session, json!({ "action": "secret_verify_done" }));
    result
}

/// Whether the page a secret was typed into is gone: its window closed, or, in a browser, neither the field it went into
/// nor the document it was in is part of the app's accessibility tree any more (a browser keeps a page it left for a
/// while, cut off from the tree), and the window shows another document (another AT-SPI object), which finished loading.
/// A page that only changed its address or its content, as single-page apps do, is still the same page; a window outside
/// a browser stays one a secret was typed into. Anything unclear counts as not gone.
async fn page_gone(a11y: &mut SessionA11y, guard: &Guard) -> bool {
    let window = a11y.windows.iter().find(|w| w.id == guard.window).cloned();
    let (Some(doc), Some(element)) = (guard.doc.as_deref(), guard.element.as_deref()) else {
        // Outside a browser: with its window.
        return window.is_none();
    };
    // The document first: a page still shown keeps its document in the tree.
    for id in [doc, element] {
        let Some((bus, path)) = decode_id(id) else { return false };
        if a11y.attached(&bus, &path).await != Some(false) {
            return false;
        }
    }
    // Its window closed, and no other window of the app has the page: nothing shows it.
    let Some(window) = window else { return true };
    let Some((dbus, dpath)) = new_document(a11y, &window, guard).await else {
        return false;
    };
    if encode_id(&dbus, &dpath) == doc {
        return false;
    }
    // Loaded: Chromium shows the old page's picture only until the new one first draws, which a finished page has done.
    a11y.get_states_strict(&dbus, &dpath).await.is_some_and(|st| !st.is_defunct() && !st.has(STATE_BUSY))
}

/// The document the window shows now: where the old one was held (a browser puts a new page in its place, which takes a
/// few calls), else the first one in the window's tree.
async fn new_document(a11y: &mut SessionA11y, window: &WindowInfo, guard: &Guard) -> Option<(String, String)> {
    if let Some((hbus, hpath)) = guard.holder.as_deref().and_then(decode_id) {
        let children = a11y.get_children_capped(&hbus, &hpath, MAX_CHILDREN_PER_NODE).await;
        for (cbus, cpath) in children.list {
            if a11y.get_role_name(&cbus, &cpath).await.is_some_and(|role| is_document_role(&role)) {
                return Some((cbus, cpath));
            }
        }
    }
    let (fbus, fpath) = a11y.secret_frame(window).await.ok()??;
    let mut visited = 0usize;
    let mut seen = HashSet::new();
    match find_top_document(a11y, &fbus, &fpath, 0, &mut visited, &mut seen).await {
        Scan::Found(found) => Some(found),
        _ => None,
    }
}

/// What a search of a window's accessibility tree found: the thing, or for sure nothing, or nothing as far as it could
/// tell (a limit was reached, time ran out, or a node did not answer clearly), which is not the same.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Scan<T> {
    Found(T),
    Absent,
    Unknown,
}

/// The first document shown in a window, depth first: one with an address, or any web document. Documents that are not
/// shown do not count.
fn find_top_document<'a>(
    a11y: &'a SessionA11y,
    bus: &'a str,
    path: &'a str,
    depth: usize,
    visited: &'a mut usize,
    seen: &'a mut HashSet<(String, String)>,
) -> BoxFuture<'a, Scan<(String, String)>> {
    Box::pin(async move {
        if depth > MAX_DEPTH_LIMIT || *visited >= MAX_VISITED || a11y.is_expired() {
            return Scan::Unknown;
        }
        if !seen.insert((bus.to_string(), path.to_string())) {
            return Scan::Absent;
        }
        *visited += 1;
        let Some(states) = a11y.get_states_strict(bus, path).await else { return Scan::Unknown };
        if states.is_defunct() || (depth > 0 && !states.is_visible()) {
            return Scan::Absent;
        }
        let Some(role) = a11y.get_role_name(bus, path).await else { return Scan::Unknown };
        if is_document_role(&role) && (role == "document web" || a11y.get_document_url(bus, path).await.is_some()) {
            return Scan::Found((bus.to_string(), path.to_string()));
        }
        let children = a11y.get_children_capped(bus, path, MAX_CHILDREN_PER_NODE).await;
        let mut unknown = children.more || children.unclear;
        for (cbus, cpath) in children.list {
            match find_top_document(a11y, &cbus, &cpath, depth + 1, visited, seen).await {
                Scan::Found(found) => return Scan::Found(found),
                Scan::Unknown => unknown = true,
                Scan::Absent => {}
            }
        }
        if unknown { Scan::Unknown } else { Scan::Absent }
    })
}

/// Finds the deepest visible node with `STATE_FOCUSED` inside a window's AT-SPI frame.
fn find_focused_node<'a>(
    a11y: &'a SessionA11y,
    bus: &'a str,
    path: &'a str,
    depth: usize,
    visited: &'a mut usize,
    seen: &'a mut HashSet<(String, String)>,
) -> BoxFuture<'a, Option<(String, String)>> {
    Box::pin(async move {
        if depth > MAX_DEPTH_LIMIT || *visited >= MAX_VISITED || a11y.is_expired() {
            return None;
        }
        if !seen.insert((bus.to_string(), path.to_string())) {
            return None;
        }
        *visited += 1;

        let states = a11y.get_states(bus, path).await;
        if states.is_defunct() || (depth > 0 && !states.is_visible()) {
            return None;
        }
        let self_focused = depth > 0 && states.is_focused();
        let children = a11y.get_children(bus, path).await;
        for (cbus, cpath) in children {
            if a11y.is_expired() || *visited >= MAX_VISITED {
                return None;
            }
            if let Some(found) = find_focused_node(a11y, &cbus, &cpath, depth + 1, visited, seen).await {
                return Some(found);
            }
        }
        self_focused.then(|| (bus.to_string(), path.to_string()))
    })
}

fn truncate_text(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{prefix}…") } else { prefix }
}

/// Checks whether `pid` is `ancestor` or descends from `ancestor` according to `/proc/<pid>/stat`.
pub fn is_descendant_of(mut pid: i32, ancestor: i32) -> bool {
    if pid <= 0 || ancestor <= 0 {
        return false;
    }
    for _ in 0..64 {
        if pid == ancestor {
            return true;
        }
        let Some(parent) = parent_pid(pid) else { return false };
        if parent <= 1 || parent == pid {
            return false;
        }
        pid = parent;
    }
    false
}

fn parent_pid(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_parent_pid(&stat)
}

fn parse_parent_pid(stat: &str) -> Option<i32> {
    let (_, rest) = stat.rsplit_once(") ")?;
    let mut fields = rest.split(' ');
    let _state = fields.next()?;
    fields.next()?.parse().ok()
}

fn static_code(code: &str) -> &'static str {
    match code {
        "user_in_control" => "user_in_control",
        "no_session" => "no_session",
        "focus_changed" => "focus_changed",
        "not_found" => "not_found",
        "invalid_params" => "invalid_params",
        "out_of_screen" => "out_of_screen",
        "timeout" => "timeout",
        "no_ri3" => "no_ri3",
        "a11y_unavailable" => "a11y_unavailable",
        "domain_mismatch" => "domain_mismatch",
        "domain_changed" => "domain_changed",
        "not_editable" => "not_editable",
        "not_password_field" => "not_password_field",
        "not_focused" => "not_focused",
        "secret_protected" => "secret_protected",
        "ambiguous_window" => "ambiguous_window",
        "window_gone" => "window_gone",
        "not_responding" => "not_responding",
        "session_stopping" => "session_stopping",
        "disabled" => "disabled",
        "not_focusable" => "not_focusable",
        "focus_unconfirmed" => "focus_unconfirmed",
        "text_unconfirmed" => "text_unconfirmed",
        _ => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(text: &str, start: usize, selected: usize) -> FieldSnapshot {
        let element = (":1.5".to_string(), "/a".to_string());
        let expectation = FieldExpectation { element, value: text.into(), caret: start, verify: Verify::Exact, before: None };
        FieldSnapshot { expectation, selected }
    }

    const EXACT: Option<Verified> = Some(Verified::Exact);
    const FORMATTED: Option<Verified> = Some(Verified::Formatted);

    #[test]
    fn what_a_field_has_to_show_after_typing() {
        // Appended at the text cursor, in place of a selection, and after text typed before.
        let exact = Verify::Exact;
        assert_eq!(snapshot("123456789012", 12, 0).typed("123", exact).value, "123456789012123");
        assert_eq!(snapshot("https://old.example/", 0, 20).typed("https://new.example/", exact).value, "https://new.example/");
        assert_eq!(snapshot("Zażółć", 2, 2).typed("XY", exact).value, "ZaXYłć");
        let typed = snapshot("ab", 1, 0).typed("ż", Verify::Formatted);
        assert_eq!((typed.value.as_str(), typed.caret, typed.verify), ("ażb", 2, Verify::Formatted));
        // The mode of the last text counts.
        let then = typed.then("ó", exact);
        assert_eq!((then.value.as_str(), then.verify), ("ażób", exact));
    }

    #[test]
    fn a_field_shows_what_it_has_to_exactly() {
        let empty = || snapshot("", 0, 0);
        // Round 6: a full field with maxlength=12 contains 123 and 012 after they were dropped.
        let full = snapshot("123456789012", 12, 0);
        for more in ["999", "123", "012", "!!!"] {
            for verify in [Verify::Exact, Verify::Formatted] {
                assert_eq!(shows_expected("123456789012", None, &full.typed(more, verify), false), None, "{more}");
            }
        }
        assert_eq!(shows_expected("123456789012", None, &snapshot("12345678901", 11, 0).typed("2", Verify::Exact), false), EXACT);
        // Round 7: a field of digits only and a limit of 12 dropped what changes the value, and it passed.
        for (typed, shown) in [("12,34", "1234"), ("-27.50", "2750"), ("123456789012!", "123456789012"), ("!?!", "")] {
            for verify in [Verify::Exact, Verify::Formatted] {
                assert_eq!(shows_expected(shown, None, &empty().typed(typed, verify), false), None, "{typed} {verify:?}");
            }
        }
        // A field that formats what it takes: only where that was asked for.
        assert_eq!(shows_expected("(123) 456-7890", None, &empty().typed("1234567890", Verify::Exact), false), None);
        assert_eq!(shows_expected("(123) 456-7890", None, &empty().typed("1234567890", Verify::Formatted), false), FORMATTED);
        assert_eq!(shows_expected("1234567890", None, &empty().typed("1234567890", Verify::Formatted), false), EXACT);
        // The browser's own address bar completes what was typed, selected after it; a page's field does not count.
        let typed = snapshot("https://old.example/", 0, 20).typed("exam", Verify::Exact);
        assert_eq!(shows_expected("example.com", Some((4, 11)), &typed, true), EXACT);
        assert_eq!(shows_expected("example.com", Some((4, 11)), &typed, false), None);
        assert_eq!(shows_expected("example.com", None, &typed, true), None);
        assert_eq!(shows_expected("an example.com", Some((7, 14)), &typed, true), None);
        assert_eq!(shows_expected("examples.com", Some((5, 12)), &typed, true), None, "not right after the text");
        assert_eq!(shows_expected("Example.com", Some((4, 11)), &typed, true), None, "not exactly the text");
        // What set_text set.
        let element = (":1.5".into(), "/a".into());
        let set = FieldExpectation { element, value: "abc".into(), caret: 3, verify: Verify::Exact, before: None };
        assert_eq!(shows_expected("abc", None, &set, false), EXACT);
        assert_eq!(shows_expected("ab", None, &set, false), None);
        assert_eq!(shows_expected("kept", None, &set, false), None);
        assert_eq!(shows_expected("ABC", None, &set, false), None);
        assert_eq!(shows_expected("ABC", None, &FieldExpectation { verify: Verify::Formatted, ..set }, false), FORMATTED);
    }

    #[test]
    fn roles_by_name() {
        let numbers = |filter: &str| {
            let bits = role_bits(filter).unwrap_or_default();
            (0..ROLE_NAMES.len()).filter(|n| bits[n / 32] & (1 << (n % 32)) != 0).collect::<Vec<_>>()
        };
        // As at-spi2-core's AtspiRole numbers them; ATK's names too.
        assert_eq!(numbers("heading"), [83]);
        assert_eq!(numbers("link"), [88]);
        assert_eq!(numbers("push button"), [43, 129]);
        assert_eq!(numbers("button"), [43, 44, 52, 62, 129]);
        assert_eq!(numbers("switch"), [130]);
        assert_eq!(numbers("statusbar"), [54]);
        assert_eq!(numbers("document web"), [95]);
        assert_eq!(numbers("entry"), [79]);
        assert_eq!(role_bits("no such role"), None);
        assert_eq!(ROLE_WORDS, 5);
    }

    #[test]
    fn what_a_formatting_field_may_add() {
        // Spaces and brackets anywhere, separators between letters or digits, another case.
        for (shown, typed) in [
            ("(123) 456-7890", "1234567890"),
            ("4111 1111 1111 1111", "4111111111111111"),
            ("12/31/2026", "12312026"),
            ("1,234,567", "1234567"),
            ("1.234,50", "1234,50"),
            ("12:30", "1230"),
            ("SW1A 1AA", "sw1a1aa"),
            ("+48 123\u{a0}456", "+48123456"),
            ("-27.50", "-27.50"),
        ] {
            assert!(formatted_as(shown, typed), "{shown:?} shows {typed:?}");
        }
        // Never a character that was typed and is not there, nor a sign or a separator at an end.
        for (shown, typed) in [
            ("1234", "12,34"),
            ("2750", "-27.50"),
            ("27.50", "-27.50"),
            ("-2750", "-27.50"),
            ("123456789012", "123456789012!"),
            ("", "!?!"),
            ("-1234", "1234"),
            ("1234.", "1234"),
            (".5", "5"),
            ("(123) 456-7890", "123-456-7890"),
            ("1234x", "1234"),
            ("12 34", "1235"),
        ] {
            assert!(!formatted_as(shown, typed), "{shown:?} does not show {typed:?}");
        }
    }

    #[test]
    fn element_ids_round_trip() {
        let id = encode_id(":1.5", "/org/a11y/atspi/accessible/157");
        assert_eq!(id, "1.5/157");
        assert_eq!(decode_id(&id), Some((":1.5".into(), "/org/a11y/atspi/accessible/157".into())));

        let custom = encode_id(":1.9", "/custom/node/3");
        assert_eq!(custom, "1.9:/custom/node/3");
        assert_eq!(decode_id(&custom), Some((":1.9".into(), "/custom/node/3".into())));

        let well_known = encode_id("org.example.App", "/org/a11y/atspi/accessible/root");
        assert_eq!(well_known, "=org.example.App/root");
        assert_eq!(decode_id(&well_known), Some(("org.example.App".into(), "/org/a11y/atspi/accessible/root".into())));

        assert_eq!(decode_id(""), None);
        assert_eq!(decode_id("bad"), None);
        assert_eq!(decode_id("1.5/"), None);
        assert_eq!(decode_id("1.5:/org/a11y/atspi/null"), None);
    }

    #[test]
    fn state_bits_decode_accurately() {
        // Real Chromium button state observed in dev container: ENABLED | FOCUSABLE | SENSITIVE | SHOWING | VISIBLE.
        let button = StateSet::from_vec(&[1124075776, 0]);
        assert!(button.is_visible());
        assert!(!button.is_focused());
        assert!(!button.is_editable());
        assert_eq!(button.names(), ["focusable", "enabled"]);

        // Real Chromium focused entry state: + EDITABLE + FOCUSED + SINGLE_LINE + SELECTABLE_TEXT.
        let focused_entry = StateSet::from_vec(&[1191188864, 64]);
        assert!(focused_entry.is_visible());
        assert!(focused_entry.is_focused());
        assert!(focused_entry.is_editable());
        assert_eq!(focused_entry.names(), ["focused", "focusable", "enabled", "editable"]);

        // Hidden Chromium chrome panel: ENABLED | SENSITIVE (neither SHOWING nor VISIBLE).
        let hidden = StateSet::from_vec(&[16777472, 0]);
        assert!(!hidden.is_visible());

        // Read-only editable field is not editable.
        let readonly = StateSet::from_vec(&[1 << STATE_EDITABLE, 1 << (STATE_READ_ONLY - 32)]);
        assert!(!readonly.is_editable());
    }

    #[test]
    fn proc_stat_parent_parsing_handles_parens_in_comm() {
        assert_eq!(parse_parent_pid("42 (Web Content (1)) S 17 42 42 0 -1"), Some(17));
        assert_eq!(parse_parent_pid("invalid"), None);
    }

    #[test]
    fn pick_click_action_handles_gtk_and_chromium() {
        assert_eq!(pick_click_action("button", &["Click".into()]), Some(0));
        assert_eq!(pick_click_action("entry", &["showMenu".into(), "Activate".into()]), Some(1));
        assert_eq!(pick_click_action("button", &["".into(), "".into()]), Some(0));
        assert_eq!(pick_click_action("panel", &["".into()]), None);
        assert_eq!(pick_click_action("button", &[]), None);
    }

    #[test]
    fn ancestor_chain_validation_fails_closed_on_incomplete_or_missing_urls() {
        let step = |bus: &str, path: &str, role: &str, url: Option<&str>| AncestorStep {
            bus: bus.into(),
            path: path.into(),
            role: role.into(),
            document_url: url.map(String::from),
        };
        let frame = (":1.1", "/org/a11y/atspi/accessible/1");

        // Valid chain: password input -> iframe doc -> top doc -> frame.
        let valid = vec![
            step(":1.1", "/org/a11y/atspi/accessible/20", "password text", Some("https://example.test/inner")),
            step(":1.1", "/org/a11y/atspi/accessible/10", "document web", Some("https://example.test/inner")),
            step(":1.1", "/org/a11y/atspi/accessible/2", "document web", Some("https://example.test/login")),
            step(":1.1", "/org/a11y/atspi/accessible/1", "frame", None),
        ];
        assert_eq!(
            validate_ancestor_chain(&valid, frame, true).unwrap(),
            (vec!["https://example.test/inner".into(), "https://example.test/login".into()], Some("1.1/2".into()))
        );

        // Broken chain (Parent failed before reaching frame) -> rejected even when inner doc had a valid URL!
        let broken = vec![
            step(":1.1", "/org/a11y/atspi/accessible/20", "password text", Some("https://example.test/inner")),
            step(":1.1", "/org/a11y/atspi/accessible/10", "document web", Some("https://example.test/inner")),
        ];
        assert_eq!(validate_ancestor_chain(&broken, frame, false).unwrap_err().code, "domain_mismatch");

        // Outer document missing URL -> rejected (prevents iframe bypass when outer document fails to report URL)!
        let missing_outer_url = vec![
            step(":1.1", "/org/a11y/atspi/accessible/20", "password text", Some("https://example.test/inner")),
            step(":1.1", "/org/a11y/atspi/accessible/10", "document web", Some("https://example.test/inner")),
            step(":1.1", "/org/a11y/atspi/accessible/2", "document web", None),
            step(":1.1", "/org/a11y/atspi/accessible/1", "frame", None),
        ];
        assert_eq!(validate_ancestor_chain(&missing_outer_url, frame, true).unwrap_err().code, "domain_mismatch");

        // Wrong frame reached -> rejected!
        let wrong_frame = vec![
            step(":1.1", "/org/a11y/atspi/accessible/20", "password text", Some("https://example.test/login")),
            step(":1.1", "/org/a11y/atspi/accessible/2", "document web", Some("https://example.test/login")),
            step(":1.1", "/org/a11y/atspi/accessible/99", "frame", None),
        ];
        assert_eq!(validate_ancestor_chain(&wrong_frame, frame, true).unwrap_err().code, "domain_mismatch");
    }

    #[test]
    fn match_window_for_frame_rejects_unrelated_and_ambiguous_windows() {
        let windows = vec![
            WindowInfo {
                id: 10,
                app_id: Some("chromium".into()),
                title: Some("Login - Chromium".into()),
                pid: Some(100),
                focused: true,
                transient_for: None,
                surface_origin: (0.0, 0.0),
            },
            WindowInfo {
                id: 20,
                app_id: Some("gtk".into()),
                title: Some("Notes".into()),
                pid: Some(200),
                focused: false,
                transient_for: None,
                surface_origin: (0.0, 0.0),
            },
        ];
        // Matches its own PID cleanly.
        assert_eq!(match_window_for_frame(&windows, 200, "Notes", true).unwrap().unwrap().id, 20);
        // Unknown PID (e.g. background helper process) MUST NOT fall back to the focused Chromium window!
        assert!(match_window_for_frame(&windows, 999, "Other", true).unwrap().is_none());

        // Two windows of the same process with identical titles -> MUST refuse as ambiguous!
        let dup_windows = vec![
            WindowInfo {
                id: 30,
                app_id: Some("chromium".into()),
                title: Some("Sign in - Chromium".into()),
                pid: Some(300),
                focused: true,
                transient_for: None,
                surface_origin: (0.0, 0.0),
            },
            WindowInfo {
                id: 31,
                app_id: Some("chromium".into()),
                title: Some("Sign in - Chromium".into()),
                pid: Some(300),
                focused: false,
                transient_for: None,
                surface_origin: (0.0, 0.0),
            },
        ];
        assert_eq!(
            match_window_for_frame(&dup_windows, 300, "Sign in - Chromium", false).unwrap_err().code,
            "ambiguous_window"
        );
        assert_eq!(
            match_window_for_frame(&dup_windows, 300, "Sign in - Chromium", true).unwrap_err().code,
            "ambiguous_window"
        );

        // Two windows of the same process with distinct titles -> matched cleanly!
        let distinct_windows = vec![
            WindowInfo {
                id: 40,
                app_id: Some("chromium".into()),
                title: Some("Bank - Chromium".into()),
                pid: Some(400),
                focused: true,
                transient_for: None,
                surface_origin: (0.0, 0.0),
            },
            WindowInfo {
                id: 41,
                app_id: Some("chromium".into()),
                title: Some("Docs - Chromium".into()),
                pid: Some(400),
                focused: false,
                transient_for: None,
                surface_origin: (0.0, 0.0),
            },
        ];
        assert_eq!(match_window_for_frame(&distinct_windows, 400, "Bank - Chromium", true).unwrap().unwrap().id, 40);
        assert_eq!(match_window_for_frame(&distinct_windows, 400, "Docs - Chromium", true).unwrap().unwrap().id, 41);
    }

    #[test]
    fn pick_unique_frame_refuses_ties() {
        let mk = |path: &str, pid_matches: bool, exact_title: bool| FrameCandidate {
            bus: ":1.1".into(),
            path: path.into(),
            pid_matches,
            exact_title,
            partial_title: false,
            app_id_matches: true,
            visible: true,
        };
        let tied = vec![mk("/a", true, true), mk("/b", true, true)];
        assert_eq!(pick_unique_frame(&tied).unwrap_err().code, "ambiguous_window");
        let unique = vec![mk("/a", true, true), mk("/b", true, false)];
        assert_eq!(pick_unique_frame(&unique).unwrap(), Some((":1.1".into(), "/a".into())));
        assert_eq!(pick_unique_frame(&[]).unwrap(), None);
    }

    #[test]
    fn secret_frames_are_bound_to_their_window_beyond_doubt() {
        let window = |id: u64, pid: u32, title: &str| WindowInfo {
            id,
            app_id: Some("chromium".into()),
            title: Some(title.into()),
            pid: Some(pid),
            focused: id == 1,
            transient_for: None,
            surface_origin: (0.0, 0.0),
        };
        let frame = |path: &str, name: Option<&str>| (":1.5".to_string(), path.to_string(), name.map(String::from));
        let bound = |windows: &[WindowInfo], frames| bind_frame(windows, &windows[0], frames, false);

        let one = [window(1, 100, "Login - Chromium")];
        assert_eq!(bound(&one, vec![frame("/f1", Some("Login - Chromium"))]).unwrap(), Some((":1.5".into(), "/f1".into())));
        // No accessibility tree at all: nothing to bind (a terminal).
        assert_eq!(bound(&one, vec![]).unwrap(), None);
        // A frame of another name only (the title changed meanwhile), or one whose name is unknown: refused.
        assert_eq!(bound(&one, vec![frame("/f1", Some("Other"))]).unwrap_err().code, "ambiguous_window");
        let unknown = vec![frame("/f1", Some("Login - Chromium")), frame("/f2", None)];
        assert_eq!(bound(&one, unknown).unwrap_err().code, "ambiguous_window");
        // Two frames of that name, e.g. a window the compositor does not show: refused, not the first one taken.
        let two = vec![frame("/f1", Some("Login - Chromium")), frame("/f2", Some("Login - Chromium"))];
        assert_eq!(bound(&one, two).unwrap_err().code, "ambiguous_window");
        // Two windows of one process with the same title: refused even with a single frame of that name.
        let twins = [window(1, 100, "Login - Chromium"), window(2, 100, "Login - Chromium")];
        assert_eq!(bound(&twins, vec![frame("/f1", Some("Login - Chromium"))]).unwrap_err().code, "ambiguous_window");
        // Two windows of one process with other titles: each binds to its own frame.
        let pair = [window(1, 100, "Bank - Chromium"), window(2, 100, "Docs - Chromium")];
        let frames = vec![frame("/f1", Some("Docs - Chromium")), frame("/f2", Some("Bank - Chromium"))];
        assert_eq!(bound(&pair, frames).unwrap(), Some((":1.5".into(), "/f2".into())));
        // The same title in another process does not count.
        let others = [window(1, 100, "Login - Chromium"), window(2, 200, "Login - Chromium")];
        assert_eq!(bound(&others, vec![frame("/f1", Some("Login - Chromium"))]).unwrap(), Some((":1.5".into(), "/f1".into())));
    }

    #[test]
    fn a_field_contains_what_was_typed() {
        let contains = Some(Verified::Contains);
        let (exact, formatted) = (Verify::Exact, Verify::Formatted);
        assert_eq!(shows_typed("https://example.com/", "https://example.com/", exact), contains);
        assert_eq!(shows_typed("example.com/path", "example.com", exact), contains, "the address bar completes it");
        assert_eq!(shows_typed("data:text/html,<title>Text</title>", "https://example.com/", exact), None, "the old address");
        assert_eq!(shows_typed("", "abc", exact), None);
        // Round 7 took letters and digits alone: a field that dropped a comma, a minus or a sign showed it.
        assert_eq!(shows_typed("1234", "12,34", exact), None);
        assert_eq!(shows_typed("2750", "-27.50", formatted), None);
        assert_eq!(shows_typed("+-", "*/", formatted), None);
        assert_eq!(shows_typed("ABC", "abc", exact), None, "another case only formatted");
        // Formatted, in a run of the text.
        assert_eq!(shows_typed("ABC", "abc", formatted), FORMATTED);
        assert_eq!(shows_typed("(123) 456-7890", "1234567890", exact), None);
        assert_eq!(shows_typed("Tel. (123) 456-7890", "1234567890", formatted), FORMATTED);
        assert_eq!(shows_typed("x 123 456 y", "123456", formatted), FORMATTED);
        assert_eq!(shows_typed("x 123-456 y", "-123456", formatted), None);
    }

    #[test]
    fn only_a_wait_that_saw_the_change_confirms_the_renderer() {
        // equals on another field, or length 5 from 13000 to 18000: held at the first look, so nothing is confirmed.
        assert!(!confirms(&json!({}), true, true));
        // The counter reached 5000 while it waited.
        assert!(confirms(&json!({}), true, false));
        // contains and min_length hold on the way.
        assert!(!confirms(&json!({}), false, false));
        // The agent says it is the final result.
        assert!(confirms(&json!({ "confirm_renderer": true }), true, true));
        assert!(confirms(&json!({ "confirm_renderer": true }), false, true));
        assert!(!confirms(&json!({ "confirm_renderer": false }), true, true));
    }

    #[test]
    fn frames_named_with_more_than_the_title_bind_only_beyond_doubt() {
        let window = |id: u64, pid: u32, title: &str, parent: Option<u64>| WindowInfo {
            id,
            app_id: Some("chromium".into()),
            title: Some(title.into()),
            pid: Some(pid),
            focused: id == 1,
            transient_for: parent,
            surface_origin: (0.0, 0.0),
        };
        let frame = |path: &str, name: &str| (":1.5".to_string(), path.to_string(), Some(name.to_string()));
        let bound = |windows: &[WindowInfo], at: usize, frames| bind_frame(windows, &windows[at], frames, false);
        let at = |path: &str| Some((":1.5".to_string(), path.to_string()));

        // Astra's Incognito window: the compositor has its title, AT-SPI adds "(Incognito)"; also translated.
        let one = [window(1, 100, "ri3 · Text - Chromium", None)];
        assert_eq!(bound(&one, 0, vec![frame("/f1", "ri3 · Text - Chromium (Incognito)")]).unwrap(), at("/f1"));
        assert_eq!(bound(&one, 0, vec![frame("/f1", "ri3 · Text - Chromium (tryb incognito)")]).unwrap(), at("/f1"));
        // A tab that plays sound: its state in the middle of the name.
        let song = [window(1, 100, "Song - Chromium", None)];
        assert_eq!(bound(&song, 0, vec![frame("/f1", "Song - Audio playing - Chromium")]).unwrap(), at("/f1"));
        // Not a frame that only shares words, nor one that starts otherwise.
        assert_eq!(bound(&one, 0, vec![frame("/f1", "Other - ri3 · Text - Chromium")]).unwrap_err().code, "ambiguous_window");
        assert_eq!(bound(&one, 0, vec![frame("/f1", "ri3 · Text")]).unwrap_err().code, "ambiguous_window");
        // Two such frames: refused.
        let two = vec![frame("/f1", "ri3 · Text - Chromium (Incognito)"), frame("/f2", "ri3 · Text - Chromium (Guest)")];
        assert_eq!(bound(&one, 0, two).unwrap_err().code, "ambiguous_window");
        // An exact name comes first, also beside a frame named with more.
        let both = vec![frame("/f1", "ri3 · Text - Chromium (Incognito)"), frame("/f2", "ri3 · Text - Chromium")];
        assert_eq!(bound(&one, 0, both).unwrap(), at("/f2"));

        // Two Incognito windows whose titles' words are in each other's names: each binds to its own.
        let pair = [window(1, 100, "Text - Chromium", None), window(2, 100, "Text 2 - Chromium", None)];
        let frames = || vec![frame("/f1", "Text - Chromium (Incognito)"), frame("/f2", "Text 2 - Chromium (Incognito)")];
        assert_eq!(bound(&pair, 0, frames()).unwrap(), at("/f1"));
        assert_eq!(bound(&pair, 1, frames()).unwrap(), at("/f2"));
        // An Incognito window beside an ordinary one of the same browser.
        let mixed = vec![frame("/f1", "Text - Chromium"), frame("/f2", "Text 2 - Chromium (Incognito)")];
        assert_eq!(bound(&pair, 1, mixed.clone()).unwrap(), at("/f2"));
        assert_eq!(bound(&pair, 0, mixed).unwrap(), at("/f1"));
        // Only the other window's frame is there (its own is not yet): refused, not the other's taken.
        assert_eq!(bound(&pair, 1, vec![frame("/f1", "Text - Chromium (Incognito)")]).unwrap_err().code, "ambiguous_window");
        assert_eq!(bound(&pair, 0, vec![frame("/f2", "Text 2 - Chromium (Incognito)")]).unwrap_err().code, "ambiguous_window");
        // Two windows that are named like the one frame left as closely: refused.
        let close = [window(1, 100, "A - Chromium", None), window(2, 100, "A - Chromium (Incognito)", None)];
        assert_eq!(bound(&close, 0, vec![frame("/f1", "A - Chromium (Incognito) (Guest)")]).unwrap_err().code, "ambiguous_window");

        // Round 5 holds: a frame named like a window of the process is never another's, a dialog's included.
        let editor = [
            window(1, 100, "notes.txt - Editor", None),
            window(2, 100, "untitled 2 - Editor", None),
            window(3, 100, "Save As", Some(2)),
        ];
        let frames = vec![frame("/f2", "untitled 2 - Editor"), frame("/f3", "Save As")];
        assert_eq!(bound(&editor, 0, frames).unwrap_err().code, "ambiguous_window");
        let frames = vec![frame("/f2", "untitled 2 - Editor"), frame("/f3", "notes.txt - Editor"), frame("/f4", "Save As")];
        assert_eq!(bound(&editor, 2, frames).unwrap(), at("/f4"));
        assert!(!is_dialog_of(&editor, &editor[2], 1), "the Save As of another window of the process");
    }

    #[test]
    fn a_dialog_belongs_to_the_window_it_is_transient_for_not_to_its_process() {
        let window = |id: u64, pid: u32, parent: Option<u64>| WindowInfo {
            id,
            app_id: Some("mousepad".into()),
            title: Some(format!("w{id}")),
            pid: Some(pid),
            focused: false,
            transient_for: parent,
            surface_origin: (0.0, 0.0),
        };
        // Astra's Mousepad: document 12, document 16 of the same process, 16's Save As 17 and its question 18.
        let windows = [
            window(12, 100, None),
            window(16, 100, None),
            window(17, 100, Some(16)),
            window(18, 100, Some(17)),
            window(30, 200, Some(12)),
            window(40, 100, Some(99)),
        ];
        let of = |id: u64, parent: u64| is_dialog_of(&windows, windows.iter().find(|w| w.id == id).unwrap(), parent);
        assert!(!of(17, 12), "the Save As of another window of the process");
        assert!(!of(18, 12), "and what it asks");
        assert!(!of(16, 12), "another window of the process is no dialog");
        assert!(of(17, 16) && of(18, 16), "a dialog of a dialog counts");
        assert!(!of(30, 12), "another process (a portal) does not");
        assert!(!of(40, 12), "a parent that is not in the session");
        assert!(!of(12, 12) && !of(17, 999), "no window is its own dialog, nor one of a window that is gone");
        // A loop of parents ends.
        let looped = [window(1, 100, Some(2)), window(2, 100, Some(1)), window(3, 100, None)];
        assert!(!is_dialog_of(&looped, &looped[0], 3));
    }

    #[test]
    fn untitled_windows_bind_only_where_they_are_the_only_ones() {
        let window = |id: u64, title: Option<&str>| WindowInfo {
            id,
            app_id: None,
            title: title.map(String::from),
            pid: Some(100),
            focused: false,
            transient_for: None,
            surface_origin: (0.0, 0.0),
        };
        let frame = |path: &str, name: &str| (":1.5".to_string(), path.to_string(), Some(name.to_string()));
        let windows = [window(1, None), window(2, Some("Doc"))];
        let frames = || vec![frame("/doc", "Doc"), frame("/question", "")];
        // Never for a secret; for a pinned batch the one untitled window of its process and the one unnamed frame.
        assert_eq!(bind_frame(&windows, &windows[0], frames(), false).unwrap_err().code, "ambiguous_window");
        assert_eq!(bind_frame(&windows, &windows[0], frames(), true).unwrap(), Some((":1.5".into(), "/question".into())));
        let two = [window(1, None), window(2, Some(""))];
        assert_eq!(bind_frame(&two, &two[0], frames(), true).unwrap_err().code, "ambiguous_window");
        let unnamed = vec![frame("/doc", "Doc"), frame("/a", ""), frame("/b", "")];
        assert_eq!(bind_frame(&windows, &windows[0], unnamed, true).unwrap_err().code, "ambiguous_window");
        // GTK's question: no title, named after its kind in AT-SPI; the one frame named like no window.
        let question = vec![frame("/doc", "Doc"), frame("/q", "Question")];
        assert_eq!(bind_frame(&windows, &windows[0], question, true).unwrap(), Some((":1.5".into(), "/q".into())));
        assert_eq!(match_window_for_frame(&windows, 100, "Question", false).unwrap().unwrap().id, 1);
        // A frame of a window that is not shown besides it: two such frames, refused.
        let hidden = vec![frame("/doc", "Doc"), frame("/q", "Question"), frame("/h", "Preferences")];
        assert_eq!(bind_frame(&windows, &windows[0], hidden, true).unwrap_err().code, "ambiguous_window");
        // A titled window still binds only by its title.
        let doc = vec![frame("/doc", "Doc"), frame("/q", "Question")];
        assert_eq!(bind_frame(&windows, &windows[1], doc, true).unwrap(), Some((":1.5".into(), "/doc".into())));
    }

    #[test]
    fn a_tree_read_screen_first_comes_out_in_document_order() {
        let item = |name: &str| json!({ "name": name });
        // Read the screen first: the end of the article (0.1.700) before its start and the header.
        let read = vec![
            (vec![0, 1], item("main")),
            (vec![0, 1, 700], item("External links")),
            (vec![0, 1, 700, 2], item("External site 2")),
            (vec![0, 0], item("header")),
            (vec![0, 1, 3], item("Paragraph 3")),
            // An unnamed wrapper (0.1.700.1) was left out: what is in it goes to the heading's parent.
            (vec![0, 1, 700, 1, 0], item("External site 1")),
        ];
        let tree = nest(read);
        assert_eq!(
            tree,
            json!([
                { "name": "header" },
                { "name": "main", "children": [
                    { "name": "Paragraph 3" },
                    { "name": "External links", "children": [{ "name": "External site 1" }, { "name": "External site 2" }] },
                ] },
            ])
            .as_array()
            .unwrap()
            .clone()
        );
    }

    #[test]
    fn a_selection_replaced_in_text_beyond_u_ffff_is_told_by_the_text() {
        let chars = |s: &str| s.chars().collect::<Vec<char>>();
        let check = |before: &str, caret_before, after: &str, caret_after, typed: &str| {
            replaced_selection(&chars(before), caret_before, &chars(after), caret_after, &chars(typed))
        };
        // "ab🚀cd", 🚀cd selected from the end (cursor at 2), replaced by XYZ.
        assert!(check("ab🚀cd", 2, "abXYZ", 5, "XYZ"));
        // Selected from the start (cursor at its end, 5), and with emoji in what is typed.
        assert!(check("ab🚀cd", 5, "ab🛰 x", 5, "🛰 x") || check("ab🚀cd", 2, "ab🛰 x", 5, "🛰 x"));
        assert!(check("🚀 go 🚀!", 7, "🚀 go 🌍", 6, "🌍"));
        // Half of it typed yet: the end of the text is not what followed the selection.
        assert!(!check("ab🚀cd", 2, "abXcd", 3, "XYZ"));
        assert!(!check("ab🚀cd", 2, "abXY", 4, "XYZ"));
        // "aa" then "aaaa" typed half: the cursor was at neither end of a selection that would explain it.
        assert!(!check("aa🚀", 3, "aa🚀aa", 5, "aaaa"));
        // The text before the selection changed, or the cursor is not after what was typed.
        assert!(!check("ab🚀cd", 2, "aXXYZ", 5, "XYZ"));
        assert!(!check("ab🚀cd", 2, "abXYZ", 4, "XYZ"));
    }

    #[test]
    fn guards_concern_their_window_and_its_process() {
        let window = |id: u64, pid: Option<u32>| WindowInfo {
            id,
            app_id: None,
            title: None,
            pid,
            focused: false,
            transient_for: None,
            surface_origin: (0.0, 0.0),
        };
        let windows = [window(1, Some(100)), window(2, Some(100)), window(3, Some(200)), window(4, None)];
        let guard = Guard { serial: 7, window: 1, doc: None, element: None, holder: None, pid: None };
        let of = |id| guards_of(std::slice::from_ref(&guard), &windows, id).len();
        // The window itself and another of its browser (a window the page opened); not other apps.
        assert_eq!((of(1), of(2), of(3), of(4), of(99)), (1, 1, 0, 0, 0));
        // Once its own window closed, by the process it was made for.
        let gone = Guard { window: 50, pid: Some(100), ..guard.clone() };
        let of = |id| guards_of(std::slice::from_ref(&gone), &windows, id).len();
        assert_eq!((of(1), of(2), of(3)), (1, 1, 0));
    }

    /// A node that answers as told, counting the calls.
    struct FakeNode {
        count: Option<i32>,
        /// What `GetChildren` gives; `None` as for a reply too large to take apart.
        all: Option<usize>,
        /// How many children `GetChildAtIndex` finds; past them it answers that there are none, or nothing clear.
        real: usize,
        unclear_past: bool,
        calls: std::cell::Cell<usize>,
    }

    impl ChildSource for FakeNode {
        async fn child_count(&self) -> Result<Option<i32>, Unclear> {
            self.calls.set(self.calls.get() + 1);
            Ok(self.count)
        }
        async fn all_children(&self) -> Option<Vec<(String, String)>> {
            self.calls.set(self.calls.get() + 1);
            self.all.map(|n| (0..n).map(|i| (":1.1".to_string(), format!("/c{i}"))).collect())
        }
        async fn child_at(&self, index: i32) -> Result<Option<(String, String)>, Unclear> {
            self.calls.set(self.calls.get() + 1);
            match (index as usize) < self.real {
                true => Ok(Some((":1.1".to_string(), format!("/c{index}")))),
                false if self.unclear_past => Err(Unclear),
                false => Ok(None),
            }
        }
    }

    #[test]
    fn web_pages_drawn_at_a_scale_are_placed_where_they_are() {
        // Chromium in a session drawn at 2.6, as seen live: the page's document and its web view (logical pixels).
        let web = WebScale::of((26, 252, 3318, 1792), (10, 97, 1276, 689)).expect("scaled");
        assert!((web.scale - 2.6).abs() < 0.01, "{}", web.scale);
        // Its Submit button: on the screen at 470, 487 in the frame, 79x38.
        assert_eq!(web.map((1222, 1267, 206, 98)), (470, 487, 79, 38));
        // The document itself is where its web view is.
        assert_eq!(web.map((26, 252, 3318, 1792)), (10, 97, 1276, 689));
        // At scale 1, or with sizes that disagree, nothing changes.
        assert!(WebScale::of((10, 97, 1276, 689), (10, 97, 1276, 689)).is_none());
        assert!(WebScale::of((10, 97, 1276, 1400), (10, 97, 1276, 689)).is_none());
        assert!(WebScale::of((0, 0, 0, 0), (10, 97, 1276, 689)).is_none());
    }

    #[test]
    fn value_condition_matching_and_validation() {
        assert_eq!(ValueCondition::from_params(&json!({})).unwrap_err().code, "invalid_params");
        let c = ValueCondition::from_params(&json!({ "equals": "2000", "length": 4 })).unwrap();
        assert!(c.matches("2000", 4));
        assert!(!c.matches("200", 3));
        assert!(!c.matches("2001", 4));

        let c = ValueCondition::from_params(&json!({ "contains": "ready", "min_length": 5, "non_empty": true })).unwrap();
        assert!(c.matches("status: ready", 13));
        assert!(!c.matches("wait", 4));

        let c = ValueCondition::from_params(&json!({ "not_equals": "0", "non_empty": true })).unwrap();
        assert!(!c.matches("0", 1));
        assert!(!c.matches("", 0));
        assert!(c.matches("42", 2));

        // Password role selector is refused upfront without touching D-Bus.
        assert_eq!(
            wait_for_value("nowhere", &json!({ "role": "password text", "non_empty": true })).unwrap_err().code,
            "secret_protected"
        );
    }

    #[test]
    fn children_are_read_within_bounds_whatever_a_node_says() {
        let read = |count: Option<i32>, all: Option<usize>, real: usize, unclear_past: bool| {
            let node = FakeNode { count, all, real, unclear_past, calls: std::cell::Cell::new(0) };
            let children = zbus::block_on(bounded_children(&node, 8));
            (children.list.len(), children.more, children.unclear, node.calls.get())
        };
        // Honest and small: one call for the count, one for all of them.
        assert_eq!(read(Some(5), Some(5), 5, false), (5, false, false, 2));
        assert_eq!(read(Some(0), Some(0), 0, false), (0, false, false, 1));
        // More than the limit: never asked for all at once, one by one up to the limit.
        assert_eq!(read(Some(i32::MAX), Some(1_000_000), 1_000_000, false), (8, true, false, 9));
        // A count that lies low, with an answer that is too large or too long: one by one, and said to be cut.
        assert_eq!(read(Some(3), None, 1_000_000, false), (8, true, false, 11));
        assert_eq!(read(Some(3), Some(1_000_000), 1_000_000, false), (8, true, false, 11));
        // No count: one by one up to the limit, and one more to tell whether there are more.
        assert_eq!(read(None, Some(1_000_000), 1_000_000, false), (8, true, false, 10));
        assert_eq!(read(None, None, 4, false), (4, false, false, 6));
        // Fewer than it said, or no clear answer: not a complete list.
        assert_eq!(read(Some(6), None, 4, false), (4, false, true, 7));
        assert_eq!(read(None, None, 4, true), (4, false, true, 6));
    }
}
