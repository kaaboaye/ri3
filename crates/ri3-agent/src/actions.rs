//! The Computer Use actions, shared by the CLI and the MCP server. Names and parameters follow Anthropic's
//! computer-use toolset so harnesses can map them one to one.

use std::cell::Cell;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::a11y::{FieldExpectation, FieldSnapshot, Verify};
use crate::session::{Failure, Reply, to_session};

/// Pause before screenshots so the previous action's result is on screen.
const SETTLE_MS: u64 = 250;
/// At the end of a batch the picture has to be still for so long, unless that takes too long (an animation, a blinking
/// text cursor).
const STILL: Duration = Duration::from_millis(300);
const STILL_AT_MOST: Duration = Duration::from_secs(2);

/// How long `wait_for_control` waits unless told otherwise, and how often it looks.
const CONTROL_WAIT: f64 = 60.0;
const CONTROL_POLL: Duration = Duration::from_millis(200);

/// `launch` watches what it started for so long: until a window opens, and after the command ended successfully without
/// one, as when it hands over to an app that runs already.
const LAUNCH: Duration = Duration::from_secs(5);
const HANDED_OVER: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(50);

/// Long texts are typed in pieces of so many characters. A session ri3 from before it waited for the app (`paced`) gets
/// a pause between them: an app that does not keep up with its input loses its connection.
const PIECE: usize = 200;
const PIECE_PAUSE: Duration = Duration::from_millis(40);

/// Return after typing waits until the app is ready for it (see [`submit_guard`]), at most so long.
const SUBMIT_PATIENCE: f64 = 1.0;

/// Return right after typing into a browser's text field waits so long for it to show the text (see [`submit_guard`]).
const BROWSER_SUBMIT_PATIENCE: Duration = Duration::from_secs(2);

/// Typing right after a key combination into a browser waits until it reacted, at most so long (see
/// [`shortcut_guard`]), and for so long without anything drawn.
const SHORTCUT_PATIENCE: f64 = 1.0;
const SHORTCUT_QUIET: f64 = 0.03;
/// Typing right after a shortcut into the address bar (Ctrl+L) waits so long for that to have the focus.
const ADDRESS_BAR_PATIENCE: Duration = Duration::from_secs(1);

thread_local! {
    /// Whether the last input was typed text.
    static TYPED: Cell<bool> = const { Cell::new(false) };
    /// What was typed since the last other input, from its last line or tab on (never a secret): what a text field
    /// has to show before Return submits it.
    static TYPED_TEXT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// Whether the last input was a key combination with Ctrl, Alt or Super (a shortcut).
    static SHORTCUT: Cell<bool> = const { Cell::new(false) };
    /// Whether that shortcut, or the one right before the text typed last, puts the focus into a browser's address bar.
    static ADDRESS_BAR: Cell<bool> = const { Cell::new(false) };
    /// What the browser's text field has to show after the text typed since the last other input, or what the last
    /// `set_text` set, where that is known: Return checks it (see [`submit_guard`]).
    static EXPECTED: std::cell::RefCell<Option<FieldExpectation>> = const { std::cell::RefCell::new(None) };
    /// Whether Return may follow the `type` running now (in a batch, the next input is no other one).
    static SUBMIT_MAY_FOLLOW: Cell<bool> = const { Cell::new(true) };
    /// What the `type` running now leaves in its field, for [`EXPECTED`] once it succeeded.
    static TYPING_EXPECTED: std::cell::RefCell<Option<FieldExpectation>> = const { std::cell::RefCell::new(None) };
    /// How Return checks the field after the text: `verify` of the last `type` or `set_text`.
    static VERIFY: Cell<Verify> = const { Cell::new(Verify::Exact) };
}

/// Actions that give the apps input. A batch with some ends when the apps took it all (see `sync`).
/// Releases (`left_mouse_up`) are excluded so releasing a held button is never blocked by focus/window guards.
const INPUT: [&str; 13] = [
    "mouse_move", "left_click", "right_click", "middle_click", "double_click", "triple_click", "left_mouse_down",
    "left_click_drag", "scroll", "type", "key", "hold_key", "key_down",
];
/// How long typing may take in ri3, and how often to ask whether it is done.
const TYPING: Duration = Duration::from_secs(30);
const TYPING_POLL: Duration = Duration::from_millis(5);

pub struct Action {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON schema of the parameters (besides `session`).
    pub params: fn() -> Value,
    /// Those it does not work without.
    pub required: &'static [&'static str],
}

fn coordinate(description: &str) -> Value {
    json!({ "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2, "description": description })
}

fn none() -> Value {
    json!({})
}

fn click() -> Value {
    json!({
        "coordinate": coordinate("[x, y] in screenshot pixels; omit to click where the pointer is"),
        "text": { "type": "string", "description": "modifiers to hold, e.g. \"ctrl\" or \"ctrl+shift\"" },
    })
}

fn at() -> Value {
    json!({ "coordinate": coordinate("[x, y] in screenshot pixels") })
}

/// `verify` of `set_text` and `type`: how the field is checked (see `a11y::Verify`).
fn verify_param(what: &str) -> Value {
    json!({
        "enum": [true, false, "exact", "formatted"],
        "description": format!(
            "how {what} the text: true or \"exact\" (default): exactly, so that a field that dropped a character \
             (12,34 → 1234, -27.50 → 2750, one past maxlength) fails with text_unconfirmed; \"formatted\" for a field \
             that formats what it takes: it may add spaces, brackets, and separators (- . , / :) between letters or \
             digits, and change their case ((123) 456-7890 for 1234567890), but every character typed has to be there \
             in its order, so type the digits without separators; false: not at all (verified: skipped), for a field \
             that shows what it takes differently (a date picker)"
        ),
    })
}

fn settle_param() -> Value {
    json!({
        "type": "string",
        "enum": ["reaction", "input", "none"],
        "description": "how long the picture waits after the last action. \"reaction\" (default): until the app took \
                        the input, drew, and showed no later reaction for ~0.25 s (dialogs, page updates, suggestions). \
                        \"input\": only until it took the input and drew that (~0.05 s): for typing, scrolling, moving \
                        the text cursor. \"none\": at once",
    })
}

fn confirm_renderer_param() -> Value {
    json!({
        "type": "boolean",
        "description": "true: what this waits for is the final result of the keys sent to the browser before it (the \
                        counter at 5000), so once it holds, the next picture counts the browser's renderer as done with \
                        them (settled). Without it only a wait that was not yet true when it began confirms them, and of \
                        wait_for_value only equals or length",
    })
}

fn element_selector() -> Value {
    json!({
        "id": { "type": "string", "description": "short element id from elements, e.g. \"1.2/157\"" },
        "role": { "type": "string", "description": "role filter (case-insensitive substring), e.g. \"button\", \"entry\", \"password text\", \"heading\", \"link\"; in a browser it makes the search quick and complete on long pages" },
        "name": { "type": "string", "description": "name/label filter (case-insensitive; exact match preferred)" },
        "index": { "type": "integer", "description": "0-based index when several elements match role/name (default 0)" },
        "window": { "type": "integer", "description": "window id from windows; defaults to the focused window" },
        "document": { "type": "boolean", "description": "only in the web page shown (its document), not the browser's own tabs, toolbar and menus" },
    })
}

pub const ACTIONS: &[Action] = &[
    Action {
        name: "screenshot",
        description: "Take a settled screenshot of the session (default full 1280x800). Coordinates of all other actions are always in full 1280x800 pixels. Prefer ending a batch with screenshot: true instead of calling this separately after actions. While a window a secret was typed into may still show it, that window is covered (listed in redacted).",
        params: || json!({
            "scale": { "type": "number", "description": "optional scale factor 0.25-1.0 for a smaller preview image (default 1.0); action coordinates stay in 1280x800 pixels" },
            "settle": settle_param(),
        }),
        required: &[],
    },
    Action {
        name: "zoom",
        description: "Settled screenshot of a region at full resolution, for reading small text. Can also be requested at the end of a batch.",
        params: || json!({
            "region": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4, "description": "[x0, y0, x1, y1] in screenshot pixels" },
            "settle": settle_param(),
        }),
        required: &["region"],
    },
    Action { name: "left_click", description: "Click the left mouse button.", params: click, required: &[] },
    Action { name: "right_click", description: "Click the right mouse button.", params: click, required: &[] },
    Action { name: "middle_click", description: "Click the middle mouse button.", params: click, required: &[] },
    Action { name: "double_click", description: "Double-click the left mouse button.", params: click, required: &[] },
    Action { name: "triple_click", description: "Triple-click the left mouse button.", params: click, required: &[] },
    Action {
        name: "left_click_drag",
        description: "Press the left button at start_coordinate, drag to coordinate, release.",
        params: || json!({ "start_coordinate": coordinate("[x, y] where the drag starts"), "coordinate": coordinate("[x, y] where it ends") }),
        required: &["start_coordinate", "coordinate"],
    },
    Action { name: "mouse_move", description: "Move the pointer.", params: at, required: &["coordinate"] },
    Action { name: "left_mouse_down", description: "Press the left button (and keep it pressed).", params: click, required: &[] },
    Action { name: "left_mouse_up", description: "Release the left button.", params: click, required: &[] },
    Action { name: "cursor_position", description: "Where the pointer is, in screenshot pixels.", params: none, required: &[] },
    Action {
        name: "scroll",
        description: "Scroll the mouse wheel.",
        params: || json!({
            "coordinate": coordinate("[x, y] to scroll at; optional"),
            "scroll_direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
            "scroll_amount": { "type": "integer", "description": "wheel clicks, default 3" },
        }),
        required: &["scroll_direction"],
    },
    Action {
        name: "type",
        description: "Type text into the focused window. Any Unicode works, emoji included, regardless of the keyboard layout, \
                      also in X11 apps; an X11 window that cannot confirm keys (no _NET_WM_PING, like xterm) refuses \
                      characters the layout lacks with x11_unsupported, nothing typed. Line ends and tabs press Return and Tab. Give text, or from_command for a secret: the program's output \
                      is typed but never shown to you, and only where expect_domain, expect_url or expect_window says. \
                      Right after a shortcut into a browser (Ctrl+L) it waits until the browser acted on it; Return right \
                      after typing into a browser's text field (a line end at the end of text, or key Return after it) \
                      waits until the field shows exactly what it had with the text in place of its selection (the \
                      address bar may complete it with a suggestion after it, selected), else it fails with \
                      text_unconfirmed and Return is not pressed (a field that drops characters: maxlength, digits \
                      only, a page that stops keys). The reply of what pressed Return says how the field was checked: \
                      verified exact, formatted, contains (the focus came to the field while typing: it contains the \
                      text), unreadable (no text to read; not checked) or skipped. After Ctrl+L, Alt+D or Ctrl+T it fails with \
                      text_unconfirmed, Return not pressed, also where no text field has the focus at all.",
        params: || json!({
            "text": { "type": "string" },
            "verify": verify_param("Return after the text checks that the browser's text field shows"),
            "from_command": {
                "type": "array",
                "items": { "type": "string" },
                "description": "a program and its arguments, run without a shell, e.g. [\"op\", \"read\", \"op://Private/GitHub/password\"]. \
                                Its output without the last line end is typed, one character at a time, into the focused \
                                field. Needs exactly one of expect_domain, expect_url (a web page) or expect_window (an app \
                                that is no browser). It may ask the user first, e.g. for approval in 1Password. Errors only \
                                say that it failed. Afterwards screenshots and that page's text are withheld until the page \
                                is replaced by another one (see unlock_screenshots).",
            },
            "timeout": { "type": "number", "description": "seconds from_command may take, default 120" },
            "expect_domain": {
                "type": "string",
                "description": "with from_command: the focused field has to be in an https:// page of exactly this host \
                                (e.g. \"github.com\"; Unicode or punycode), and so has every frame it is in",
            },
            "expect_url": {
                "type": "string",
                "description": "with from_command: as expect_domain, from a URL: its host, and its port and path (as a \
                                prefix) if given; http:// only for localhost, 127.0.0.1 and [::1]",
            },
            "include_subdomains": {
                "type": "boolean",
                "description": "with expect_domain or expect_url: also allow subdomains (*.host); refused for public suffixes \
                                (com, co.uk, github.io …), IP addresses and localhost",
            },
            "allow_http_localhost": {
                "type": "boolean",
                "description": "with expect_domain localhost, 127.0.0.1 or ::1: also allow http://",
            },
            "expect_window": {
                "type": "object",
                "description": "with from_command, for an app that is no browser (a terminal, pinentry): the focused \
                                window has to have exactly this app_id and/or title",
                "properties": { "app_id": { "type": "string" }, "title": { "type": "string" } },
            },
            "expect_password": {
                "type": "boolean",
                "description": "with from_command: the focused element has to be a password field",
            },
        }),
        required: &[],
    },
    Action {
        name: "key",
        description: "Press a key or combination, e.g. \"Return\", \"ctrl+l\", \"ctrl+shift+t\", \"alt+F4\".",
        params: || json!({ "text": { "type": "string" }, "repeat": { "type": "integer", "description": "1-100, default 1" } }),
        required: &["text"],
    },
    Action {
        name: "hold_key",
        description: "Hold a key or combination down for a number of seconds.",
        params: || json!({ "text": { "type": "string" }, "duration": { "type": "number", "description": "seconds" } }),
        required: &["text", "duration"],
    },
    Action { name: "wait", description: "Wait for a number of seconds.", params: || json!({ "duration": { "type": "number", "description": "seconds" } }), required: &["duration"] },
    Action {
        name: "launch",
        description: "Start a program inside the session (shell command), e.g. \"chromium https://example.com\". Returns the \
                      windows it opened within a few seconds, or the exit status and the end of its output if it failed.",
        params: || json!({ "command": { "type": "string" } }),
        required: &["command"],
    },
    Action {
        name: "i3_command",
        description: "Run i3 commands in the session's own window manager, which never affects the user's: e.g. \
                      \"[class=\\\"foot\\\"] focus\", \"floating toggle\", \"layout splith\", \"kill\". Windows open tabbed, \
                      each with the whole screen.",
        params: || json!({ "command": { "type": "string" } }),
        required: &["command"],
    },
    Action {
        name: "windows",
        description: "List the session's windows: app id, title, focus, visibility, geometry in screenshot pixels; and \
                      whether the user is in control.",
        params: none,
        required: &[],
    },
    Action {
        name: "elements",
        description: "List UI elements of the focused (or specified) window from its AT-SPI accessibility tree: short id, \
                      role, name, description, text/value, states, and bounding rect in screenshot pixels. Supports role \
                      and name filters, interactive-only mode, flat list (default) or nested tree. What is on the \
                      screen is read first, so it is found also on a page too large to read in full (truncated: true), \
                      and a flat list has it first, then the rest, each in page order.",
        params: || json!({
            "window": { "type": "integer", "description": "window id from windows; defaults to the focused window" },
            "role": { "type": "string", "description": "filter by role (case-insensitive substring), e.g. \"button\", \"entry\", \"link\"" },
            "name": { "type": "string", "description": "filter by name, description, or text (case-insensitive substring)" },
            "interactive": { "type": "boolean", "description": "only return interactive/focusable/editable elements" },
            "tree": { "type": "boolean", "description": "return nested tree with children instead of a flat list" },
            "document": { "type": "boolean", "description": "only the web page shown (its document), without the browser's own tabs, toolbar and menus" },
            "include_hidden": { "type": "boolean", "description": "include elements that are not currently visible/showing" },
            "max_elements": { "type": "integer", "description": "maximum elements to return (default 100, max 500)" },
            "max_depth": { "type": "integer", "description": "maximum tree depth (default 20, max 64)" },
            "max_text": { "type": "integer", "description": "maximum characters of text/description per element (default 120)" },
        }),
        required: &[],
    },
    Action {
        name: "click_element",
        description: "Activate or click a UI element by id (from elements) or by role and/or name. Uses the AT-SPI action \
                      when available, otherwise clicks the center of its bounding rectangle. A disabled element is \
                      refused with disabled, and nothing is clicked.",
        params: element_selector,
        required: &[],
    },
    Action {
        name: "focus_element",
        description: "Move keyboard focus to a UI element by id or by role and/or name (via AT-SPI GrabFocus, or by \
                      clicking its center). Succeeds only once the accessibility tree shows the focus on it (or in it), \
                      so a type after it goes there; else it fails with disabled, not_focusable or focus_unconfirmed \
                      and a batch stops before typing anywhere else.",
        params: element_selector,
        required: &[],
    },
    Action {
        name: "set_text",
        description: "Replace the text of an editable field identified by id or role/name (via AT-SPI EditableText, or \
                      focus + select-all + type where EditableText is unavailable, only once the tree shows the focus \
                      on the field). A disabled field is refused with disabled, one that does not take the focus with \
                      not_focusable or focus_unconfirmed; no key is sent then. Then it checks that the field shows \
                      exactly the text (a few ms) and fails with text_unconfirmed where it does not (a field that drops \
                      characters: maxlength, digits only, a page that stops keys; one that formats it, like a phone \
                      number, passes with verify: \"formatted\"): Return right after it is not pressed then either. \
                      The reply says how it was checked: verified exact, formatted, unreadable (its text cannot be \
                      read; not checked) or skipped (verify: false). Refuses password fields: use focus_element and \
                      type with from_command and expect_domain for secrets.",
        params: || {
            let mut p = element_selector();
            p["text"] = json!({ "type": "string", "description": "new text for the field (never pass secrets here)" });
            p["verify"] = verify_param("checks that the field shows");
            p
        },
        required: &["text"],
    },
    Action {
        name: "unlock_screenshots",
        description: "Show the window a secret was typed into again in screenshots, and give out its page's text, although \
                      the page is still there (a single-page app, a terminal). Only when you are sure the secret is not \
                      shown: e.g. a terminal that does not echo it. Replacing the page or closing its window does it by \
                      itself.",
        params: none,
        required: &[],
    },
    Action {
        name: "session_status",
        description: "Whether the user is in control of the session, the screen size, which window has the focus, and how long \
                      the picture has been still.",
        params: none,
        required: &[],
    },
    Action {
        name: "wait_for_control",
        description: "Wait until the user is no longer in control of the session (after a user_in_control error).",
        params: || json!({ "timeout": { "type": "number", "description": "seconds, default 60" } }),
        required: &[],
    },
    Action {
        name: "wait_for_window",
        description: "Wait until a window matching window_id, title and/or app_id is open and drawn (optionally focused). Useful inside \
                      batch to pause for dialogs (e.g. Save As) or newly opened windows before continuing.",
        params: || json!({
            "window_id": { "type": "integer", "description": "window id from windows" },
            "title": { "type": "string", "description": "window title to match (exact, or regex when regex is true)" },
            "app_id": { "type": "string", "description": "window app_id / X11 class to match (exact, or regex when regex is true)" },
            "regex": { "type": "boolean", "description": "treat title and app_id as regular expressions, default false" },
            "focused": { "type": "boolean", "description": "also require the matching window to have keyboard focus, default false" },
            "timeout": { "type": "number", "description": "seconds to wait, default 5" },
        }),
        required: &[],
    },
    Action {
        name: "expect_focus",
        description: "Assert that the currently focused window matches window_id, title and/or app_id; fails with code focus_changed \
                      otherwise. Use inside batch before typing or shortcuts so the batch stops if focus moved.",
        params: || json!({
            "window_id": { "type": "integer", "description": "expected focused window id from windows" },
            "title": { "type": "string", "description": "expected focused window title (exact, or regex when regex is true)" },
            "app_id": { "type": "string", "description": "expected focused window app_id / X11 class (exact, or regex when regex is true)" },
            "regex": { "type": "boolean", "description": "treat title and app_id as regular expressions, default false" },
        }),
        required: &[],
    },
    Action {
        name: "wait_for_change",
        description: "Wait until pixels inside a region change, e.g. where a result, a message or a list will appear. \
                      Always give the region: without one any change counts, also a blinking text cursor or a hover \
                      effect, and it returns within milliseconds. Useful inside batch after clicking a button or \
                      submitting a form.",
        params: || json!({
            "region": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4, "description": "[x0, y0, x1, y1] in screenshot pixels: the part of the screen that will change. Without it, the whole screen (any change, even a blinking text cursor)" },
            "timeout": { "type": "number", "description": "seconds to wait, default 5" },
        }),
        required: &[],
    },
    Action {
        name: "wait_for_idle",
        description: "Wait until the window with the focus has taken all input and stopped changing (nothing drawn for \
                      0.25 s, or longer adaptively after heavy input). Use inside batch before a key that submits what \
                      was just typed (Return in a file dialog, a form with suggestions), or after opening a dialog, so \
                      the app is ready for it. After many keys into a browser it also waits, at most 2 s, until 5 ms \
                      a key have passed (its renderer may still work through them); renderer_unconfirmed: true if \
                      that was not enough, and the next picture says so too.",
        params: || json!({
            "timeout": { "type": "number", "description": "seconds to wait, default 5" },
            "quiet": { "type": "number", "description": "seconds the window has to draw nothing, default 0.25" },
        }),
        required: &[],
    },
    Action {
        name: "wait_for_element",
        description: "Wait until an AT-SPI accessibility element matching id or role/name appears in the focused (or \
                      specified) window, or with absent: true until none is left (a dialog or spinner went away). Useful \
                      inside batch after clicks or navigation instead of blind sleeps. A timeout says tree_incomplete: \
                      true where the tree was too large to search in full, so there may be one. Refuses \
                      secret-protected windows with secret_protected.",
        params: || json!({
            "absent": { "type": "boolean", "description": "wait until no matching element is left (the whole tree was searched, the element is gone, or its window closed), default false" },
            "id": { "type": "string", "description": "short element id from elements" },
            "role": { "type": "string", "description": "role filter (case-insensitive substring), e.g. \"button\", \"entry\"" },
            "name": { "type": "string", "description": "name/label/text filter (case-insensitive substring)" },
            "interactive": { "type": "boolean", "description": "only match interactive/focusable/editable elements" },
            "include_hidden": { "type": "boolean", "description": "also match elements that are not currently visible/showing" },
            "window": { "type": "integer", "description": "window id from windows; defaults to the focused window" },
            "document": { "type": "boolean", "description": "only in the web page shown (its document), not the browser's own tabs, toolbar and menus" },
            "timeout": { "type": "number", "description": "seconds to wait, default 5" },
            "confirm_renderer": confirm_renderer_param(),
        }),
        required: &[],
    },
    Action {
        name: "wait_for_value",
        description: "Wait until an AT-SPI accessibility element's text or value satisfies a condition (equals, \
                      not_equals, contains, length, min_length, or non_empty). Reliable way to wait for a browser \
                      renderer (Chromium/Firefox) to finish processing heavy input or DOM updates: equals or length \
                      that did not hold when it began confirms the keys before it (or any condition with \
                      confirm_renderer: true). Refuses secret-protected windows and password fields with \
                      secret_protected.",
        params: || {
            let mut p = element_selector();
            p["equals"] = json!({ "type": "string", "description": "element text/value must equal this string" });
            p["not_equals"] = json!({ "type": "string", "description": "element text/value must differ from this string" });
            p["contains"] = json!({ "type": "string", "description": "element text/value must contain this substring" });
            p["length"] = json!({ "type": "integer", "description": "exact character length of the element text" });
            p["min_length"] = json!({ "type": "integer", "description": "minimum character length of the element text" });
            p["non_empty"] = json!({ "type": "boolean", "description": "element text/value must be non-empty" });
            p["timeout"] = json!({ "type": "number", "description": "seconds to wait, default 5" });
            p["confirm_renderer"] = confirm_renderer_param();
            p
        },
        required: &[],
    },
    Action {
        name: "wait_for_state",
        description: "Wait until an AT-SPI element (by id or role/name) has a state, or with value: false no longer has \
                      it: checked, selected, enabled, focused, expanded, pressed, editable, busy, indeterminate, invalid, \
                      visible. E.g. a checkbox that became checked, a button that became enabled, a menu that expanded.",
        params: || {
            let mut p = element_selector();
            p["state"] = json!({ "type": "string", "enum": crate::a11y::WAITABLE_STATES.iter().map(|(name, _)| *name).collect::<Vec<_>>() });
            p["value"] = json!({ "type": "boolean", "description": "true (default): until it has the state; false: until it has not" });
            p["include_hidden"] = json!({ "type": "boolean", "description": "also elements that are not shown (the options of a closed list)" });
            p["timeout"] = json!({ "type": "number", "description": "seconds to wait, default 5" });
            p["confirm_renderer"] = confirm_renderer_param();
            p
        },
        required: &["state"],
    },
    Action {
        name: "select_option",
        description: "Choose an option in a dropdown (<select>, GTK combo box) or list by its name or index, through \
                      AT-SPI, without opening it; checks that the list then shows it. A disabled option is refused at \
                      once with the code disabled, and nothing changes. The list by id or role/name, e.g. \
                      {\"role\": \"combo box\", \"name\": \"Country\", \"option\": \"Poland\"}.",
        params: || {
            let mut p = element_selector();
            p["option"] = json!({ "type": "string", "description": "the option's name: exact (ignoring case), else the first that starts with it, else contains it" });
            p["option_index"] = json!({ "type": "integer", "description": "0-based index of the option instead" });
            p
        },
        required: &[],
    },
    Action {
        name: "scroll_into_view",
        description: "Scroll the page or list until an AT-SPI element (by id or role/name, also one off the screen) is \
                      on the screen, and give its rect there. Then click it by coordinates or click_element.",
        params: element_selector,
        required: &[],
    },
    Action {
        name: "batch",
        description: "Run several actions in a row in one call — the fastest way to drive an app. Validates all options \
                      and actions upfront before running anything. Combine actions with wait_for_window, expect_focus, \
                      wait_for_change (with a region), wait_for_idle, wait_for_element, wait_for_value and wait_for_state, and end with \
                      screenshot: true or zoom to get the settled picture (with input_acked, settled, settle_reason and \
                      waited_ms). Input goes at the pace of the app: by default, if the window that received previous \
                      input disappears (closes or crashes), the batch stops with window_gone and a screenshot so nothing \
                      leaks into another window, while clean closure of a dialog or same-process child window and normal \
                      focus switches to another existing or newly opened window continue into the new window. Pass \
                      target_window_id to strictly pin the whole batch (keyboard focus and pointer coordinates) to one \
                      window (failing with focus_changed if focus or pointer targets move elsewhere; add allow_dialogs: \
                      true for its dialogs: transient for it, also through another dialog, not those of another window \
                      of the app). Results are compact by default: counts, inspection/wait results, \
                      errors and skipped steps, without plain successes of input actions (compact: false lists every \
                      step). Give a step \"optional\": true to go on when it fails with not_found or timeout (an element \
                      or dialog that may not be there): it is marked skipped. Give it \"if\" to run it only when an \
                      element is there ({\"element\": {…}}), is not ({\"absent\": {…}}) or a window is open \
                      ({\"window\": {…}}), now or within \"timeout\" seconds; else it is skipped with reason \
                      condition_false, or tree_incomplete where the accessibility tree was too large to tell (if: \
                      \"unknown\"), and when it runs and fails, the batch stops.",
        params: || json!({
            "actions": {
                "type": "array",
                "description": "actions as for their own tools, with the name in \"action\": e.g. [{\"action\": \"key\", \"text\": \"ctrl+s\"}, \
                                {\"action\": \"wait_for_window\", \"title\": \"Save As\", \"timeout\": 3}, \
                                {\"action\": \"expect_focus\", \"title\": \"Save As\"}, {\"action\": \"type\", \"text\": \"out.txt\\n\"}]",
                "items": { "type": "object", "properties": {
                    "action": { "type": "string" },
                    "optional": { "type": "boolean", "description": "go on if this step fails with not_found or timeout" },
                    "if": { "type": "object", "description": "run this step only if the condition holds, now or within timeout seconds (default 0), else skip it (reason: condition_false, or tree_incomplete where the tree could not be searched in full): {\"element\": {role, name, id, window, document, interactive, include_hidden}} (such an element is there), {\"absent\": {…the same…}} (none is left: the whole tree searched), or {\"window\": {window_id, title, app_id, regex, focused}} (such a window is open); e.g. {\"action\": \"click_element\", \"name\": \"Accept cookies\", \"if\": {\"element\": {\"role\": \"button\", \"name\": \"Accept cookies\"}, \"timeout\": 2}}" },
                }, "required": ["action"] },
            },
            "screenshot": { "type": "boolean", "description": "end with a screenshot once the picture settles after the last action" },
            "screenshot_scale": { "type": "number", "description": "optional scale factor 0.25-1.0 for the final screenshot (default 1.0)" },
            "zoom": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4, "description": "end with this region at full resolution instead" },
            "settle": settle_param(),
            "compact": { "type": "boolean", "description": "default true: results without plain successes of input actions and of expect_focus, wait_for_change, wait_for_idle and i3_command; counts, inspection/wait results, errors and skipped steps stay. false: every step" },
            "timings": { "enum": [true, false, "summary"], "description": "default false: also timings; true: how long each step took ({index, action, ms}, skipped ones too) and the picture or the wait for the apps at the end ({action: \"screenshot\"|\"zoom\"|\"sync\", ms}); \"summary\" for many steps: {steps, by_action: {ACTION: {count, ms}}, slowest: the 5 slowest steps, end: the picture or wait at the end}" },
            "target_window_id": { "type": "integer", "description": "strictly pin the whole batch (keyboard focus and pointer coordinates) to this window id; fails with focus_changed or window_gone if focus or pointer targets move elsewhere" },
            "allow_dialogs": { "type": "boolean", "description": "with target_window_id: allow focus and pointer actions on a dialog of that window (of its process, transient for it, also through another dialog; not a dialog of another window of the app) without failing with focus_changed (default false); accessibility actions then go to whichever of the two has the focus, never the window behind the dialog" },
        }),
        required: &["actions"],
    },
];

/// AT-SPI actions a batch pinned to a window (`target_window_id`) keeps to it and, with `allow_dialogs`, its dialogs.
const A11Y_PINNED: [&str; 8] = [
    "click_element", "focus_element", "set_text", "wait_for_element", "wait_for_value", "wait_for_state", "select_option",
    "scroll_into_view",
];

/// Steps whose success compact results leave out: they only confirm that what was asked was done.
fn only_confirms(name: &str, result: &Value) -> bool {
    match name {
        "wait" | "left_mouse_up" | "expect_focus" | "wait_for_change" | "i3_command" => true,
        // `idle: false`: Return after typing went without the dialog being idle; `renderer_unconfirmed`: a browser may
        // still work through many keys.
        "wait_for_idle" => result["idle"] != false && result["renderer_unconfirmed"] != true,
        // Return after text whose field was not shown exactly as asked (or could not be read).
        _ => INPUT.contains(&name) && !matches!(result["verified"].as_str(), Some("formatted" | "contains" | "unreadable")),
    }
}

/// Actions a batch may not contain: what manages sessions, and pictures, which come at its end.
const NOT_IN_BATCH: [&str; 4] = ["batch", "screenshot", "zoom", "session_status"];

pub fn find(name: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|a| a.name == name)
}

/// Runs an action against a session. What takes time (waiting, holding a key, typing long texts) is timed here, so ri3
/// never blocks.
pub fn run(session: &str, name: &str, params: &Value) -> Reply {
    TYPING_EXPECTED.take();
    crate::a11y::SET_EXPECTATION.take();
    let reply = run_action(session, name, params);
    SUBMIT_MAY_FOLLOW.set(true);
    // What `set_text` set (also where the field did not take it) has to be in the field at Return.
    if name == "set_text"
        && let Some(expected) = crate::a11y::SET_EXPECTATION.take()
    {
        TYPED_TEXT.with_borrow_mut(|text| text.clone_from(&expected.value));
        VERIFY.set(expected.verify);
        EXPECTED.set(Some(expected));
        TYPED.set(true);
        SHORTCUT.set(false);
    } else if name == "set_text" && reply.as_ref().is_ok_and(|r| r["success"] == true) {
        // Set without being checked (verify: false): nothing is known.
        EXPECTED.set(None);
        TYPED.set(false);
    }
    if INPUT.contains(&name) {
        let ok = reply.as_ref().is_ok_and(|r| r["success"] == true);
        // Text whose Return was not pressed, as the field did not show it, is still what Return has to find there.
        let unconfirmed = name == "type" && reply.as_ref().is_ok_and(|r| r["code"] == "text_unconfirmed");
        let typed = name == "type" && (ok || unconfirmed);
        let plain = typed && params.get("from_command").is_none();
        TYPED_TEXT.with_borrow_mut(|text| match params["text"].as_str().filter(|_| plain) {
            Some(more) => {
                if !TYPED.get() {
                    text.clear();
                }
                text.push_str(if unconfirmed { more.trim_end_matches(['\n', '\r']) } else { more });
                // Only what follows the last line end or tab is in the field that has the focus now.
                if let Some(at) = text.rfind(['\n', '\r', '\t']) {
                    text.drain(..=at);
                }
            }
            None => text.clear(),
        });
        EXPECTED.set(if plain { TYPING_EXPECTED.take() } else { None });
        if name == "type" {
            // A secret's field is not checked (a password field), whatever an earlier text asked for.
            VERIFY.set(if plain { Verify::from_param(&params["verify"]).unwrap_or_default() } else { Verify::Exact });
        }
        TYPED.set(typed);
        SHORTCUT.set(name == "key" && ok && is_shortcut(params["text"].as_str().unwrap_or("")));
        // Text typed after it is in the address bar too, until a line end or a tab.
        let stays = plain && !(ok && params["text"].as_str().is_some_and(|text| text.contains(['\n', '\r', '\t'])));
        ADDRESS_BAR.set(match name {
            "key" => ok && focuses_address_bar(params["text"].as_str().unwrap_or("")),
            _ => stays && ADDRESS_BAR.get(),
        });
    }
    reply
}

/// Whether a key combination is a shortcut: with Ctrl, Alt or Super, which a browser may act on itself.
fn is_shortcut(combo: &str) -> bool {
    let mut parts: Vec<String> = combo.split('+').map(|p| p.trim().to_ascii_lowercase()).collect();
    parts.pop();
    parts.iter().any(|m| matches!(m.as_str(), "ctrl" | "control" | "alt" | "super" | "mod1" | "mod4" | "meta" | "cmd" | "logo" | "win"))
}

/// Whether a key combination puts the focus into a browser's address bar, also that of a new tab.
fn focuses_address_bar(combo: &str) -> bool {
    let combo = combo.split('+').map(|p| p.trim().to_ascii_lowercase()).collect::<Vec<_>>().join("+");
    matches!(combo.as_str(), "ctrl+l" | "control+l" | "alt+d" | "mod1+d" | "ctrl+t" | "control+t")
}

fn run_action(session: &str, name: &str, params: &Value) -> Reply {
    let mut request = params.clone();
    if !request.is_object() {
        request = json!({});
    }
    match name {
        "wait" => {
            let secs = params["duration"].as_f64().unwrap_or(1.0).clamp(0.0, 60.0);
            std::thread::sleep(Duration::from_secs_f64(secs));
            Ok(json!({ "success": true }))
        }
        "hold_key" => {
            let text = params["text"].as_str().ok_or("hold_key needs text")?;
            let secs = params["duration"].as_f64().unwrap_or(1.0).clamp(0.0, 60.0);
            let mut down_req = json!({ "action": "key_down", "text": text });
            copy_guard_fields(params, &mut down_req);
            let down = to_session(session, down_req)?;
            if down["success"] != true {
                return Ok(down);
            }
            std::thread::sleep(Duration::from_secs_f64(secs));
            let mut up = to_session(session, json!({ "action": "key_up", "text": text }))?;
            if let Some(focused) = down.get("_focused")
                && up["success"] == true
            {
                up["_focused"] = focused.clone();
            }
            Ok(up)
        }
        "type" if params.get("from_command").is_some() => crate::secret::type_output(session, params),
        "type" => {
            if crate::domain::TargetPolicy::has_policy_params(params) {
                return Err("expect_domain, expect_url, expect_window and expect_password go with from_command".into());
            }
            let guard = TypeGuard::from_params(params);
            let text = params["text"].as_str().ok_or("type needs text or from_command")?;
            let verify = Verify::from_param(&params["verify"]).map_err(|e| Failure::new("invalid_params", e))?;
            if SHORTCUT.get() {
                let waited = shortcut_guard(session)?;
                if waited["success"] != true {
                    return Ok(waited);
                }
                if ADDRESS_BAR.get() && verify != Verify::Off {
                    crate::a11y::wait_for_address_bar(session, ADDRESS_BAR_PATIENCE);
                }
            }
            // What the field had before, for Return after it.
            let submits = text.trim_end_matches(['\n', '\r']).len() < text.len();
            let before = match EXPECTED.with_borrow(Clone::clone).filter(|_| TYPED.get()) {
                Some(expected) => Some(FieldBefore::Typed(expected)),
                None if verify != Verify::Off && (submits || SUBMIT_MAY_FOLLOW.get()) => {
                    crate::a11y::browser_field_snapshot(session).map(FieldBefore::Unchanged)
                }
                None => None,
            };
            type_submitting(session, text, guard, before, verify)
        }
        "key" if is_submit(params["text"].as_str().unwrap_or("")) && TYPED.get() => {
            let typed = TYPED_TEXT.with_borrow(Clone::clone);
            let expected = EXPECTED.with_borrow(Clone::clone);
            let guard = submit_guard(session, &typed, expected.as_ref(), VERIFY.get())?;
            if guard["success"] != true {
                return Ok(guard);
            }
            request["action"] = json!(name);
            let mut reply = to_session(session, request)?;
            with_verified(&mut reply, &guard);
            Ok(reply)
        }
        "launch" => {
            request["action"] = json!("launch");
            let reply = to_session(session, request)?;
            // Without a number it did not start, or the session is from before they had some.
            match reply["launch"].as_u64() {
                Some(id) => follow_launch(session, id),
                None => Ok(reply),
            }
        }
        "screenshot" | "zoom" => {
            request["action"] = json!(name);
            let unsettled = params["settle"] == "none";
            if !params["settle"].is_string() {
                request["settle"] = json!(true);
            }
            let reply = picture(session, request)?;
            // Older ri3 versions ignore `settle` and omit `"settled"` in the reply.
            if reply["success"] == true && reply.get("settled").is_none() && !unsettled {
                let _guard = crate::timings::enter_settle();
                std::thread::sleep(Duration::from_millis(SETTLE_MS));
                let mut retry = params.clone();
                if !retry.is_object() {
                    retry = json!({});
                }
                retry["action"] = json!(name);
                return picture(session, retry);
            }
            Ok(reply)
        }
        "session_status" => {
            let mut status = with_titles(session, json!({ "action": "status" }))?;
            status["session"] = json!(session);
            Ok(status)
        }
        "windows" => with_titles(session, json!({ "action": "windows" })),
        "wait_for_window" => wait_for_window(session, request),
        // By a title: one ri3 hides after a secret counts where its page is gone, as `windows` shows it.
        "expect_focus" if params["title"].is_string() => {
            request["action"] = json!(name);
            with_titles(session, request)
        }
        "unlock_screenshots" => {
            let status = to_session(session, json!({ "action": "status" }))?;
            let guards = crate::a11y::guards(&status).into_iter().chain(crate::a11y::retired_guards(&status));
            let serials: Vec<u64> = guards.map(|g| g.serial).collect();
            let reply = to_session(session, json!({ "action": "secret_guard_clear", "serials": serials }))?;
            if reply["success"] != true {
                return Ok(reply);
            }
            Ok(json!({ "success": true, "unlocked": reply["cleared"] }))
        }
        "wait_for_control" => wait_for_control(session, params["timeout"].as_f64().unwrap_or(CONTROL_WAIT)),
        "wait_for_idle" => {
            request["action"] = json!(name);
            let reply = to_session(session, request)?;
            // A session from before it knew: as long as a settled picture takes.
            if reply["code"] == "unknown_action" {
                std::thread::sleep(Duration::from_millis(SETTLE_MS));
                return Ok(json!({ "success": true }));
            }
            Ok(reply)
        }
        "elements" => crate::a11y::elements(session, params),
        "click_element" => crate::a11y::click_element(session, params),
        "focus_element" => crate::a11y::focus_element(session, params),
        "set_text" => crate::a11y::set_text(session, params),
        "wait_for_element" => crate::a11y::wait_for_element(session, params),
        "wait_for_value" => crate::a11y::wait_for_value(session, params),
        "wait_for_state" => crate::a11y::wait_for_state(session, params),
        "select_option" => crate::a11y::select_option(session, params),
        "scroll_into_view" => crate::a11y::scroll_into_view(session, params),
        "batch" => batch(session, params),
        _ => {
            request["action"] = json!(name);
            to_session(session, request)
        }
    }
}

/// Whether a key combination submits what was typed.
fn is_submit(combo: &str) -> bool {
    matches!(combo.to_ascii_lowercase().as_str(), "return" | "enter" | "kp_enter")
}

/// Before Return after typing: the app has taken the text, and a dialog is done with it. GTK's file chooser, for one,
/// checks a typed name in the background and ignores Return (and its Save button) until it is done, for ~0.2 s. Other
/// windows only confirm they took the text, which takes a millisecond or two. A browser's text field with the focus has
/// to show `typed` (what was typed since the last other input; see `a11y::browser_field_shows`): else Return is not
/// pressed and it fails with `text_unconfirmed`, as the keys went elsewhere (round 6: after Ctrl+L into the page's
/// field, as Chromium gives the address bar the focus only once its page let the shortcut pass), and Return would submit
/// what is there. A window that went away fails it too.
///
/// `verify` says how (see `a11y::Verify`), and the reply how it came out (`verified`, see `a11y::Verified`; none outside
/// a browser, where only the wait for a dialog was done).
fn submit_guard(session: &str, typed: &str, expected: Option<&FieldExpectation>, verify: Verify) -> Reply {
    let reply = to_session(session, json!({ "action": "wait_for_idle", "submit": true, "timeout": SUBMIT_PATIENCE }))?;
    if matches!(reply["code"].as_str(), Some("window_gone" | "user_in_control")) {
        return Ok(reply);
    }
    if verify == Verify::Off {
        return Ok(json!({ "success": true, "verified": crate::a11y::Verified::Skipped.as_str() }));
    }
    if typed.is_empty() && expected.is_none() {
        return Ok(json!({ "success": true }));
    }
    match crate::a11y::browser_field_shows(session, typed, expected, verify, ADDRESS_BAR.get(), BROWSER_SUBMIT_PATIENCE) {
        Ok(Some(verified)) => Ok(json!({ "success": true, "verified": verified.as_str() })),
        Ok(None) => Ok(json!({ "success": true })),
        Err(failure) => Ok(failure.reply()),
    }
}

/// Says in `reply` how the field was checked before Return (`verified` of [`submit_guard`]'s reply), where it succeeded.
fn with_verified(reply: &mut Value, guard: &Value) {
    if reply["success"] == true
        && let Some(verified) = guard.get("verified")
    {
        reply["verified"] = verified.clone();
    }
}

/// A browser's text field before `type`: as it was read, or as text typed right before left it.
enum FieldBefore {
    Unchanged(FieldSnapshot),
    Typed(FieldExpectation),
}

impl FieldBefore {
    /// The field once it took `typed` (without line ends or tabs), checked as `verify` says.
    fn then(&self, typed: &str, verify: Verify) -> FieldExpectation {
        match self {
            FieldBefore::Unchanged(snapshot) => snapshot.typed(typed, verify),
            FieldBefore::Typed(expected) => expected.then(typed, verify),
        }
    }
}

/// Before typing right after a shortcut into a browser: it took the shortcut and drew what it does, so that the text
/// goes where the shortcut put the focus. Chromium gives a key to its page first and acts on a shortcut of its own
/// (Ctrl+L, Ctrl+T, Ctrl+F) only once the page let it pass: text typed at once went into the page's field (round 6).
/// Other windows act on a key as they take it, which ri3 waits for anyway.
fn shortcut_guard(session: &str) -> Reply {
    let status = to_session(session, json!({ "action": "status" }))?;
    if !crate::domain::is_browser_app_id(status["focused"]["app_id"].as_str()) {
        return Ok(json!({ "success": true }));
    }
    let reply = to_session(session, json!({ "action": "wait_for_idle", "quiet": SHORTCUT_QUIET, "timeout": SHORTCUT_PATIENCE }))?;
    match reply["code"].as_str() {
        Some("window_gone" | "user_in_control") => Ok(reply),
        _ => Ok(json!({ "success": true })),
    }
}

#[derive(Clone, Copy, Default)]
struct TypeGuard {
    /// Strict pinned window from `target_window_id` in a batch (`TypingGuard::Window`).
    target_window: Option<u64>,
    /// Exact focus-bound window from `set_text` / explicit `window` (`TypingGuard::Exact`).
    exact_window: Option<u64>,
    focus_serial: Option<u64>,
    /// Unpinned batch anchor (`TypingGuard::Alive` + clean dialog/same-process transition).
    prev_window: Option<u64>,
    prev_pid: Option<u32>,
    prev_dialog: bool,
    pid: Option<u32>,
    allow_dialogs: bool,
    report_focus: bool,
}

impl TypeGuard {
    fn from_params(params: &Value) -> TypeGuard {
        let target_window = params["target_window"].as_u64();
        let exact_window = if target_window.is_none() { params["window"].as_u64() } else { None };
        TypeGuard {
            target_window,
            exact_window,
            focus_serial: params["focus_serial"].as_u64(),
            prev_window: params["prev_window"].as_u64(),
            prev_pid: params["prev_pid"].as_u64().map(|p| p as u32),
            prev_dialog: params["prev_dialog"] == true,
            pid: params["target_pid"].as_u64().map(|p| p as u32),
            allow_dialogs: params["allow_dialogs"] == true,
            report_focus: params["report_focus"] == true,
        }
    }

    fn apply(self, request: &mut Value) {
        if let Some(window) = self.exact_window {
            request["window"] = json!(window);
        } else if let Some(window) = self.target_window {
            request["window"] = json!(window);
            request["target_window"] = json!(window);
        } else if let Some(prev) = self.prev_window {
            request["prev_window"] = json!(prev);
            if let Some(pid) = self.prev_pid {
                request["prev_pid"] = json!(pid);
            }
            if self.prev_dialog {
                request["prev_dialog"] = json!(true);
            }
        }
        if let Some(serial) = self.focus_serial {
            request["focus_serial"] = json!(serial);
        }
        if let Some(pid) = self.pid {
            request["target_pid"] = json!(pid);
        }
        if self.allow_dialogs {
            request["allow_dialogs"] = json!(true);
        }
        if self.report_focus {
            request["report_focus"] = json!(true);
        }
    }
}

fn copy_guard_fields(from: &Value, to: &mut Value) {
    for key in ["target_window", "prev_window", "prev_pid", "prev_dialog", "target_pid", "allow_dialogs", "report_focus"] {
        if let Some(val) = from.get(key) {
            to[key] = val.clone();
        }
    }
}

/// Types text; a line end at its end submits it, so it waits for the app first and checks the field as `verify` says
/// (see [`submit_guard`]). `before`: the browser's text field before it, where known.
fn type_submitting(
    session: &str,
    text: &str,
    mut guard: TypeGuard,
    before: Option<FieldBefore>,
    verify: Verify,
) -> Reply {
    let text = text.replace("\r\n", "\n");
    let Some(line) = text.strip_suffix('\n').filter(|line| !line.is_empty() && !line.ends_with('\n')) else {
        // After a line end or a tab the focus may be elsewhere, and the field has changed: nothing is known then.
        let expected = before.filter(|_| !text.contains(['\n', '\r', '\t'])).map(|before| before.then(&text, verify));
        let reply = type_text_with_guard(session, &text, guard)?;
        TYPING_EXPECTED.set(expected);
        return Ok(reply);
    };
    let expected = before.filter(|_| !line.contains(['\n', '\r', '\t'])).map(|before| before.then(line, verify));
    // Kept where Return is not pressed (see `run`).
    TYPING_EXPECTED.set(expected.clone());
    let mut reply = type_text_with_guard(session, line, guard)?;
    if reply["success"] != true {
        return Ok(reply);
    }
    let reported = reply.as_object_mut().and_then(|o| o.remove("_focused"));
    if let Some(focused) = &reported
        && guard.target_window.is_none()
        && guard.exact_window.is_none()
        && let Some(id) = focused["id"].as_u64()
    {
        guard.prev_window = Some(id);
        guard.prev_pid = focused["pid"].as_u64().map(|p| p as u32);
        guard.prev_dialog = focused["dialog"] == true;
    }
    // What this line types after earlier text typed right before it, which is in the same field.
    let mut typed = if TYPED.get() { TYPED_TEXT.with_borrow(Clone::clone) } else { String::new() };
    typed.push_str(line);
    if let Some(at) = typed.rfind(['\n', '\r', '\t']) {
        typed.drain(..=at);
    }
    let submit = submit_guard(session, &typed, expected.as_ref(), verify)?;
    if submit["success"] != true {
        return Ok(submit);
    }
    TYPING_EXPECTED.take();
    let mut ret = type_text_with_guard(session, "\n", guard)?;
    if let Some(focused) = reported
        && ret["success"] == true
        && ret.get("_focused").is_none()
    {
        ret["_focused"] = focused;
    }
    with_verified(&mut ret, &submit);
    Ok(ret)
}

/// Types text in pieces, bound strictly to `window` and `focus_serial` (`TypingGuard::Exact`).
pub fn type_text_exact(session: &str, text: &str, window: u64, focus_serial: Option<u64>) -> Reply {
    type_text_with_guard(
        session,
        text,
        TypeGuard { exact_window: Some(window), focus_serial, ..TypeGuard::default() },
    )
}

fn type_text_with_guard(session: &str, text: &str, mut guard: TypeGuard) -> Reply {
    let text: Vec<char> = text.replace("\r\n", "\n").chars().collect();
    let mut typed = 0;
    let mut paced = false;
    let mut reported_focus: Option<Value> = None;
    for piece in text.chunks(PIECE) {
        if typed > 0 && !paced {
            std::thread::sleep(PIECE_PAUSE);
        }
        // `wait`: ri3 answers once it is typed.
        let mut request = json!({ "action": "type", "text": piece.iter().collect::<String>(), "wait": true });
        guard.apply(&mut request);
        let mut reply = to_session(session, request)?;
        if reply["success"] != true {
            if typed > 0 {
                reply["typed"] = json!(typed);
            }
            return Ok(reply);
        }
        if let Some(focused) = reply.as_object_mut().and_then(|o| o.remove("_focused")) {
            if guard.target_window.is_none()
                && guard.exact_window.is_none()
                && let Some(id) = focused["id"].as_u64()
            {
                guard.prev_window = Some(id);
                guard.prev_pid = focused["pid"].as_u64().map(|p| p as u32);
                guard.prev_dialog = focused["dialog"] == true;
            }
            reported_focus = Some(focused);
        }
        typed += piece.len();
        paced = reply["paced"] == true;
        if !paced
            && reply["typing"].as_u64() != Some(0)
            && let Err(err) = typed_out(session)
        {
            let mut reply = err.reply();
            reply["typed"] = json!(typed);
            return Ok(reply);
        }
    }
    let mut out = json!({ "success": true });
    if let Some(focused) = reported_focus {
        out["_focused"] = focused;
    }
    Ok(out)
}

/// Waits until ri3 has typed everything: text for a field waits for the app.
pub(crate) fn typed_out(session: &str) -> Result<(), Failure> {
    let started = Instant::now();
    // A session from before it said doesn't make anything wait.
    loop {
        let status = to_session(session, json!({ "action": "status" }))?;
        if status["typing_aborted"] == true {
            return Err(Failure::new("focus_changed", "keyboard focus or text field changed while typing"));
        }
        if status["typing"].as_u64().unwrap_or(0) == 0 {
            return Ok(());
        }
        if started.elapsed() > TYPING {
            return Err(Failure::new("failed", "the text is still being typed"));
        }
        std::thread::sleep(TYPING_POLL);
    }
}

/// How long a picture may look at AT-SPI, each time: a frame or two. Whatever an app does not answer by then counts as
/// shown, so a slow or stuck app never holds up a picture; a look in the background takes over (see `verify_later`).
const LOOK_BUDGET: Duration = Duration::from_millis(40);

/// A screenshot or zoom (`request`), at once. ri3 covers windows a secret was typed into (and the other windows of their
/// processes) while their pages may show it, and windows whose guard was lifted, as a page may come back. Where an AT-SPI
/// look sees a page gone, or a lifted one still away, the picture is asked for with that window shown; it is given out
/// only if a second look, after it was taken, still sees that, and then the guard is lifted. Else the picture is taken
/// again with everything covered.
///
/// A picture that waits until the screen settles (`settle`) has ri3 wait first, and is taken after the looks: a page a
/// click replaces is gone by then.
fn picture(session: &str, mut request: Value) -> Reply {
    let status = to_session(session, json!({ "action": "status" }))?;
    let (guards, retired) = (crate::a11y::guards(&status), crate::a11y::retired_guards(&status));
    // Nothing to look at: no pages that may come back, and guards outside browsers end only with their window or an
    // unlock.
    if retired.is_empty() && guards.iter().all(|g| g.doc.is_none()) {
        return to_session(session, request);
    }
    let settled = match std::mem::take(&mut request["settle"]) {
        Value::Null | Value::Bool(false) => None,
        mode if mode == "none" => None,
        mode => {
            let _guard = crate::timings::enter_settle();
            let mut settle_req = json!({ "action": "settle", "settle": mode });
            for key in ["renderer_caught_up", "settle_from_now"] {
                if let Some(v) = request.as_object_mut().and_then(|o| o.remove(key)) {
                    settle_req[key] = v;
                }
            }
            let reply = to_session(session, settle_req)?;
            if reply["success"] != true {
                return Ok(reply);
            }
            Some(reply)
        }
    };
    // A session's ri3 that keeps looks says how often its picture changed.
    let mut reply = released_picture(session, request, status["drawn"].is_u64())?;
    // The picture itself was taken at once (`settle_reason: "settle_none"`): what counts is how the screen settled
    // before it, also where a field is not there (round 7: `settled: true` with the picture's `settle_none`).
    if let Some(settled) = settled.filter(|_| reply["success"] == true)
        && let Some(reply) = reply.as_object_mut()
    {
        for key in ["input_acked", "settled", "settle_reason", "waited_ms", "window_gone"] {
            match settled.get(key) {
                Some(val) => reply.insert(key.into(), val.clone()),
                None => reply.remove(key),
            };
        }
    }
    Ok(reply)
}

/// A picture (`request`, at once) with the windows of pages seen gone shown, see [`picture`].
///
/// What a look saw holds while nothing is drawn, and the guards and the keyboard focus stay as they were: ri3 keeps it
/// (`secret_looked`, where `keeps`), and a picture asks for it first (`"looked": true`), which ri3 checks as it takes
/// the picture. Only where it does not hold (`look_needed`) does the picture look, which costs it 10 ms or more of
/// AT-SPI; a picture by itself takes about one.
fn released_picture(session: &str, mut request: Value, keeps: bool) -> Reply {
    if keeps {
        request["release"] = json!({ "looked": true });
        let reply = to_session(session, request.clone())?;
        if reply["code"] != "look_needed" {
            return Ok(reply);
        }
    }
    let before = crate::a11y::look(session, LOOK_BUDGET)?;
    if before.cut_short {
        verify_later(session);
    }
    request["release"] = before.release();
    let reply = to_session(session, request.clone())?;
    if (before.gone.is_empty() && before.away.is_empty()) || reply["success"] != true {
        if keeps && reply["success"] == true {
            keep_look(session, &before, None);
        }
        return Ok(reply);
    }
    let after = crate::a11y::look(session, LOOK_BUDGET)?;
    let still = |seen: &[u64], now: &[u64]| seen.iter().all(|serial| now.contains(serial));
    if still(&before.gone, &after.gone) && still(&before.away, &after.away) {
        if !before.gone.is_empty() {
            to_session(session, json!({ "action": "secret_guard_lift", "serials": before.gone }))?;
        } else if keeps {
            keep_look(session, &before, Some(&after));
        }
        return Ok(reply);
    }
    if after.cut_short {
        verify_later(session);
    }
    request["release"] = Value::Null;
    to_session(session, request)
}

/// Has ri3 keep what `look` saw (and `after` saw again) for the pictures after it, see [`released_picture`]. Not a look
/// that ran out of time, which saw less than there is, nor one that saw pages gone: their guards are lifted, and the
/// next look sees them as they are then.
fn keep_look(session: &str, look: &crate::a11y::Look, after: Option<&crate::a11y::Look>) {
    if look.cut_short || after.is_some_and(|after| after.cut_short) || !look.gone.is_empty() || look.drawn.is_none() {
        return;
    }
    let _ = to_session(session, json!({ "action": "secret_looked", "release": look.release() }));
}

/// `windows`, `status` or `expect_focus` (`request`). ri3 hides the titles of apps a secret was typed into, also of
/// those whose page was replaced but may come back; where looks before and after the request see the pages gone or
/// still away, as for pictures, it is asked for with them shown, and the guards of pages gone are lifted.
fn with_titles(session: &str, mut request: Value) -> Reply {
    let status = to_session(session, json!({ "action": "status" }))?;
    let (guards, retired) = (crate::a11y::guards(&status), crate::a11y::retired_guards(&status));
    if retired.is_empty() && guards.iter().all(|g| g.doc.is_none()) {
        return to_session(session, request);
    }
    let before = crate::a11y::look(session, LOOK_BUDGET)?;
    if before.cut_short {
        verify_later(session);
    }
    if before.gone.is_empty() && before.away.is_empty() {
        return to_session(session, request);
    }
    request["release"] = json!({ "serials": before.gone, "retired": before.away, "focus_serial": before.focus_serial });
    let reply = to_session(session, request.clone())?;
    let after = crate::a11y::look(session, LOOK_BUDGET)?;
    let still = |seen: &[u64], now: &[u64]| seen.iter().all(|serial| now.contains(serial));
    if still(&before.gone, &after.gone) && still(&before.away, &after.away) {
        if !before.gone.is_empty() {
            to_session(session, json!({ "action": "secret_guard_lift", "serials": before.gone }))?;
        }
        return Ok(reply);
    }
    request["release"] = Value::Null;
    to_session(session, request)
}

/// How long a wait for a window pauses at first, and at most, before it looks again at a page whose window would match
/// by its hidden title (see [`wait_for_window`]).
const HIDDEN_PAUSE: Duration = Duration::from_millis(20);
const HIDDEN_PAUSE_MOST: Duration = Duration::from_millis(250);
/// What ri3 waits for a window by default.
const WINDOW_WAIT: f64 = 5.0;

/// `wait_for_window` (`request`). ri3 hides the titles of apps a secret was typed into; by its title such a window is
/// found, as `windows` shows it, only where looks before and after see its page gone (or a lifted one still away), and
/// its guard is lifted then. ri3 says when only such a window would match by its own title (`title_hidden`, never
/// passed on): the wait looks then, and again after a pause that grows while the page is still there, until its time is
/// up. A title that may still show the secret is never matched, also not by a pattern that would tell what is in it.
fn wait_for_window(session: &str, mut request: Value) -> Reply {
    request["action"] = json!("wait_for_window");
    if !request["title"].is_string() {
        return to_session(session, request);
    }
    let status = to_session(session, json!({ "action": "status" }))?;
    let (guards, retired) = (crate::a11y::guards(&status), crate::a11y::retired_guards(&status));
    let timeout = match &request["timeout"] {
        Value::Null => Some(WINDOW_WAIT),
        value => value.as_f64().filter(|t| t.is_finite() && (0.0..=300.0).contains(t)),
    };
    // Nothing to look at; or a timeout ri3 refuses, which it says.
    let Some(timeout) = timeout.filter(|_| !retired.is_empty() || guards.iter().any(|g| g.doc.is_some())) else {
        return to_session(session, request);
    };
    let started = Instant::now();
    let deadline = started + Duration::from_secs_f64(timeout);
    let mut pause = HIDDEN_PAUSE;
    let ask = |release: &Value, until: Instant, hidden_matches: bool| {
        let mut ask = request.clone();
        ask["release"] = release.clone();
        ask["hidden_matches"] = json!(hidden_matches);
        ask["timeout"] = json!(until.saturating_duration_since(Instant::now()).as_secs_f64());
        ask["waited_ms"] = json!(started.elapsed().as_millis() as u64);
        ask["timeout_total"] = json!(timeout);
        to_session(session, ask)
    };
    loop {
        let before = crate::a11y::look(session, LOOK_BUDGET)?;
        if before.cut_short {
            verify_later(session);
        }
        let release = json!({ "serials": before.gone, "retired": before.away, "focus_serial": before.focus_serial });
        let mut reply = ask(&release, deadline, true)?;
        if reply["code"] == "title_hidden" {
            // Its page may be about to go (a browser names the new page before it finished loading): another look after
            // a pause, and meanwhile any window that matches as things are. The last stretch has no look, so that the
            // wait ends when its time is up, as one that matches nothing does: how long it took tells nothing of the
            // hidden title.
            let last = Instant::now() + pause + 2 * LOOK_BUDGET >= deadline;
            reply = ask(&release, if last { deadline } else { Instant::now() + pause }, false)?;
            pause = (pause * 2).min(HIDDEN_PAUSE_MOST);
            if reply["code"] == "timeout" && !last {
                continue;
            }
        }
        if reply["success"] != true || (before.gone.is_empty() && before.away.is_empty()) {
            return Ok(reply);
        }
        let after = crate::a11y::look(session, LOOK_BUDGET)?;
        let still = |seen: &[u64], now: &[u64]| seen.iter().all(|serial| now.contains(serial));
        if still(&before.gone, &after.gone) && still(&before.away, &after.away) {
            if !before.gone.is_empty() {
                to_session(session, json!({ "action": "secret_guard_lift", "serials": before.gone }))?;
            }
            return Ok(reply);
        }
        // The page came back meanwhile: as things are now, once the time is up.
        if Instant::now() >= deadline {
            return ask(&Value::Null, deadline, false);
        }
    }
}

/// Starts a look in the background (`verify-secret-pages`), unless one runs: it lifts the guards whose pages it sees
/// gone, so that the next picture shows their windows without a look of its own running out of time.
fn verify_later(session: &str) {
    let claimed = to_session(session, json!({ "action": "secret_verify_claim" }));
    if !claimed.is_ok_and(|reply| reply["claimed"] == true) {
        return;
    }
    let Ok(program) = std::env::current_exe() else { return };
    let child = std::process::Command::new(program)
        .args(["--session", session, "verify-secret-pages"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match child {
        // Waited for, so that a long-running MCP server leaves no zombie.
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(_) => drop(to_session(session, json!({ "action": "secret_verify_done" }))),
    }
}

/// Waits until the user is no longer in control.
fn wait_for_control(session: &str, timeout: f64) -> Reply {
    let started = Instant::now();
    let timeout = Duration::from_secs_f64(timeout.clamp(0.0, 3600.0));
    loop {
        let status = to_session(session, json!({ "action": "status" }))?;
        if status["success"] != true {
            return Ok(status);
        }
        if status["user_in_control"] != true {
            let waited = (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
            return Ok(json!({ "success": true, "user_in_control": false, "waited_s": waited }));
        }
        if started.elapsed() >= timeout {
            let message = format!("the user is still in control after {} s", timeout.as_secs());
            return Ok(Failure::new("timeout", message).reply());
        }
        std::thread::sleep(CONTROL_POLL);
    }
}

/// Waits until the picture has not changed for a moment. Returns whether it got that still.
fn settle(session: &str) -> Result<bool, Failure> {
    let _guard = crate::timings::enter_settle();
    let started = Instant::now();
    loop {
        let status = to_session(session, json!({ "action": "status" }))?;
        // A session from before it knew. Then as for a screenshot of its own.
        let Some(still) = status["still_ms"].as_u64() else {
            std::thread::sleep(Duration::from_millis(SETTLE_MS));
            return Ok(true);
        };
        let still = Duration::from_millis(still);
        if still >= STILL {
            return Ok(true);
        }
        if started.elapsed() + STILL - still > STILL_AT_MOST {
            std::thread::sleep(STILL_AT_MOST.saturating_sub(started.elapsed()));
            return Ok(false);
        }
        std::thread::sleep(STILL - still);
    }
}

#[derive(Clone, Copy)]
struct AnchorWindow {
    id: u64,
    pid: Option<u32>,
    is_dialog: bool,
}

/// Checks `anchor` before running a secret command: when `pinned` (`target_window_id`), requires focus to stay on
/// `anchor` (or a dialog of it if `allow_dialogs`); otherwise only fails if a non-dialog window of another
/// process disappeared (`window_gone`), while `secret::type_output` enforces its own strict domain/window and
/// `TypingGuard::Exact` checks. Uses fixed messages so nothing from a window leaks.
fn check_secret_anchor(session: &str, anchor: AnchorWindow, pinned: bool, allow_dialogs: bool) -> Result<(), Value> {
    let Ok(reply) = to_session(session, json!({ "action": "windows" })) else { return Ok(()) };
    if reply["success"] != true {
        return Ok(());
    }
    let Some(windows) = reply["windows"].as_array() else { return Ok(()) };
    let target = windows.iter().find(|w| w["id"].as_u64() == Some(anchor.id));
    let focused = windows.iter().find(|w| w["focused"] == true);
    if !pinned {
        if target.is_some() {
            return Ok(());
        }
        let same_process = anchor.pid.is_some()
            && focused.and_then(|w| w["pid"].as_u64()).map(|p| p as u32) == anchor.pid;
        if anchor.is_dialog || same_process {
            return Ok(());
        }
        return Err(Failure::new("window_gone", "the target window went away; nothing was typed").reply());
    }
    if focused.and_then(|w| w["id"].as_u64()) == Some(anchor.id) {
        return Ok(());
    }
    // A dialog of the pinned window: transient for it, also through other dialogs, of its process.
    if allow_dialogs && let Some(fw) = focused {
        let list = crate::a11y::WindowInfo::list(&reply);
        if let Some(fw) = list.iter().find(|w| Some(w.id) == fw["id"].as_u64())
            && crate::a11y::is_dialog_of(&list, fw, anchor.id)
        {
            return Ok(());
        }
    }
    if target.is_none() {
        Err(Failure::new("window_gone", "the target window went away; nothing was typed").reply())
    } else {
        Err(Failure::new("focus_changed", "the focused window is not the expected one; nothing was typed").reply())
    }
}

/// What a batch step's condition came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Condition {
    Holds,
    False,
    /// It could not be told within its time: the accessibility tree was not searched in full (a page too large to read,
    /// an app that did not answer), so an element may be there or not. Not false: `element` and `absent` of the same
    /// would both be.
    TreeIncomplete,
}

/// Whether a batch step's condition (see [`validate_condition`]) holds; `Err` with the reply of what could not tell.
fn check_condition(session: &str, condition: &Value, pinned: Option<u64>, allow_dialogs: bool) -> Result<Condition, Value> {
    let timeout = condition["timeout"].as_f64().unwrap_or(0.0);
    let reply = if let Some(window) = condition.get("window") {
        let mut request = window.clone();
        request["timeout"] = json!(timeout);
        wait_for_window(session, request).unwrap_or_else(|failure| failure.reply())
    } else {
        let (selector, absent) = match condition.get("element") {
            Some(element) => (element, false),
            None => (&condition["absent"], true),
        };
        let mut params = selector.clone();
        params["absent"] = json!(absent);
        params["timeout"] = json!(timeout);
        // In a pinned batch only the window and its dialogs (see `A11Y_PINNED`).
        if let Some(id) = pinned {
            params["pinned_window"] = json!(id);
            params["allow_dialogs"] = json!(allow_dialogs);
        }
        crate::a11y::wait_for_element(session, &params).unwrap_or_else(|failure| failure.reply())
    };
    match (reply["success"] == true, reply["code"].as_str()) {
        (true, _) => Ok(Condition::Holds),
        (false, Some("timeout" | "not_found")) if reply["tree_incomplete"] == true => Ok(Condition::TreeIncomplete),
        (false, Some("timeout" | "not_found")) => Ok(Condition::False),
        _ => Err(reply),
    }
}

fn batch_invalid(message: impl Into<String>, failed_at: Option<usize>) -> Value {
    let mut reply = json!({
        "success": false,
        "code": "invalid_params",
        "error": message.into(),
        "done": 0,
    });
    if let Some(index) = failed_at {
        reply["failed_at"] = json!(index);
    }
    reply
}

fn check_finite_pair(v: &Value, label: &str) -> Result<(), String> {
    let Some(arr) = v.as_array() else {
        return Err(format!("{label} must be [x, y]"));
    };
    if arr.len() != 2 || !arr.iter().all(|x| x.as_f64().is_some_and(f64::is_finite)) {
        return Err(format!("{label} must be [x, y] of two numbers"));
    }
    Ok(())
}

fn check_finite_region(v: &Value, label: &str) -> Result<(), String> {
    let Some(arr) = v.as_array() else {
        return Err(format!("{label} must be [x0, y0, x1, y1]"));
    };
    if arr.len() != 4 || !arr.iter().all(|x| x.as_f64().is_some_and(f64::is_finite)) {
        return Err(format!("{label} must be [x0, y0, x1, y1] of four numbers"));
    }
    Ok(())
}

fn check_timeout(v: &Value, max_s: f64) -> Result<(), String> {
    if v.is_null() {
        return Ok(());
    }
    match v.as_f64() {
        Some(s) if s.is_finite() && (0.0..=max_s).contains(&s) => Ok(()),
        _ => Err(format!("timeout must be a number of seconds between 0 and {max_s}")),
    }
}

/// An element by id, or by role and/or name, with `index` and `window` as numbers.
fn check_selector(name: &str, action: &Value) -> Result<(), String> {
    let has_id = action["id"].as_str().is_some_and(|s| !s.trim().is_empty());
    let has_role = action["role"].as_str().is_some_and(|s| !s.trim().is_empty());
    let has_name = action["name"].as_str().is_some_and(|s| !s.trim().is_empty());
    if !has_id && !has_role && !has_name {
        return Err(format!("{name} needs id, or role and/or name"));
    }
    for key in ["index", "window"] {
        if !action[key].is_null() && action[key].as_u64().is_none() {
            return Err(format!("{key} must be a non-negative integer"));
        }
    }
    check_booleans(action, &["document", "include_hidden"])
}

fn check_booleans(action: &Value, keys: &[&str]) -> Result<(), String> {
    for key in keys {
        if !action[key].is_null() && !action[key].is_boolean() {
            return Err(format!("{key} must be a boolean"));
        }
    }
    Ok(())
}

/// What a batch step's `if` says: run it only if an element is there (`element`), is not there (`absent`), or a window
/// is open (`window`), now or within `timeout` seconds; else it is skipped.
fn validate_condition(condition: &Value) -> Result<(), String> {
    let Some(fields) = condition.as_object() else {
        return Err("if must be an object: {\"element\": {…}}, {\"absent\": {…}} or {\"window\": {…}}, with timeout".into());
    };
    let kinds: Vec<&str> = ["element", "absent", "window"].into_iter().filter(|k| fields.contains_key(*k)).collect();
    if kinds.len() != 1 || fields.keys().any(|k| !matches!(k.as_str(), "element" | "absent" | "window" | "timeout")) {
        return Err("if needs exactly one of element, absent or window (and timeout)".into());
    }
    check_timeout(&condition["timeout"], 300.0).map_err(|e| format!("if: {e}"))?;
    let what = &condition[kinds[0]];
    if !what.is_object() {
        return Err(format!("if: {} must be an object", kinds[0]));
    }
    let as_wait = |action: &str| {
        let mut wait = what.clone();
        wait["timeout"] = json!(0);
        validate_batch_action(action, &wait).map_err(|e| format!("if: {e}"))
    };
    match kinds[0] {
        "window" => as_wait("wait_for_window"),
        _ if what.get("absent").is_some() || what.get("timeout").is_some() => {
            Err("if: the element goes without absent and timeout (those are the condition's)".into())
        }
        _ => as_wait("wait_for_element"),
    }
}

fn validate_batch_action(name: &str, action: &Value) -> Result<(), String> {
    let Some(def) = find(name) else {
        return Err(format!("unknown action {name:?}"));
    };
    for &req in def.required {
        if action.get(req).is_none_or(Value::is_null) {
            return Err(format!("{name} requires {req}"));
        }
    }
    match name {
        "mouse_move" => check_finite_pair(&action["coordinate"], "coordinate")?,
        "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" | "left_mouse_down"
        | "left_mouse_up" => {
            if !action["coordinate"].is_null() {
                check_finite_pair(&action["coordinate"], "coordinate")?;
            }
            if !action["text"].is_null() && !action["text"].is_string() {
                return Err("text (modifiers) must be a string".into());
            }
        }
        "left_click_drag" => {
            check_finite_pair(&action["start_coordinate"], "start_coordinate")?;
            check_finite_pair(&action["coordinate"], "coordinate")?;
        }
        "scroll" => {
            if !action["coordinate"].is_null() {
                check_finite_pair(&action["coordinate"], "coordinate")?;
            }
            match action["scroll_direction"].as_str() {
                Some("up" | "down" | "left" | "right") => {}
                other => return Err(format!("unknown scroll_direction {other:?}")),
            }
            if !action["scroll_amount"].is_null() && !action["scroll_amount"].as_f64().is_some_and(f64::is_finite) {
                return Err("scroll_amount must be a finite number".into());
            }
        }
        "type" => {
            if action.get("from_command").is_some() {
                if action.get("text").is_some() {
                    return Err("type takes text or from_command, not both".into());
                }
                let cmd: Option<Vec<&str>> =
                    action["from_command"].as_array().and_then(|a| a.iter().map(Value::as_str).collect());
                if cmd.as_ref().is_none_or(Vec::is_empty) {
                    return Err("from_command must be a non-empty array of strings".into());
                }
                crate::domain::TargetPolicy::from_params_required(action).map_err(|f| f.message)?;
                check_timeout(&action["timeout"], 3600.0)?;
            } else {
                if crate::domain::TargetPolicy::has_policy_params(action) {
                    return Err("expect_domain, expect_url, expect_window and expect_password go with from_command".into());
                }
                let Some(text) = action["text"].as_str() else {
                    return Err("type needs text or from_command".into());
                };
                Verify::from_param(&action["verify"])?;
                if let Some(c) = text.chars().find(|&c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
                    return Err(format!("cannot type the control character U+{:04X}; use the key action for keys", c as u32));
                }
            }
        }
        "key" => {
            if action["text"].as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err("key needs non-empty text".into());
            }
            if !action["repeat"].is_null() && action["repeat"].as_u64().is_none() {
                return Err("repeat must be a non-negative integer".into());
            }
        }
        "hold_key" => {
            if action["text"].as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err("hold_key needs non-empty text".into());
            }
            match action["duration"].as_f64() {
                Some(s) if s.is_finite() && s >= 0.0 => {}
                _ => return Err("duration must be a non-negative number of seconds".into()),
            }
        }
        "wait" => match action["duration"].as_f64() {
            Some(s) if s.is_finite() && s >= 0.0 => {}
            _ => return Err("duration must be a non-negative number of seconds".into()),
        },
        "launch" | "i3_command" => {
            if action["command"].as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err(format!("{name} needs non-empty command"));
            }
        }
        "wait_for_window" | "expect_focus" => {
            let has_id = match (&action["window_id"], &action["id"]) {
                (Value::Null, Value::Null) => false,
                (v, Value::Null) | (Value::Null, v) => {
                    if v.as_u64().is_none() {
                        return Err("window_id must be a non-negative integer".into());
                    }
                    true
                }
                (a, b) => match (a.as_u64(), b.as_u64()) {
                    (Some(x), Some(y)) if x == y => true,
                    _ => return Err("window_id and id must match when both are given".into()),
                },
            };
            let has_title = match &action["title"] {
                Value::Null => false,
                Value::String(_) => true,
                _ => return Err("title must be a string".into()),
            };
            let has_app = match &action["app_id"] {
                Value::Null => false,
                Value::String(_) => true,
                _ => return Err("app_id must be a string".into()),
            };
            if !has_id && !has_title && !has_app {
                return Err(format!("{name} needs window_id, title or app_id"));
            }
            if !action["regex"].is_null() && !action["regex"].is_boolean() {
                return Err("regex must be a boolean".into());
            }
            if name == "wait_for_window" {
                if !action["focused"].is_null() && !action["focused"].is_boolean() {
                    return Err("focused must be a boolean".into());
                }
                check_timeout(&action["timeout"], 300.0)?;
            }
        }
        "wait_for_change" => {
            if !action["region"].is_null() {
                check_finite_region(&action["region"], "region")?;
            }
            check_timeout(&action["timeout"], 300.0)?;
        }
        "wait_for_idle" => {
            check_timeout(&action["timeout"], 300.0)?;
            if !action["quiet"].is_null() {
                match action["quiet"].as_f64() {
                    Some(s) if s.is_finite() && (0.0..=5.0).contains(&s) => {}
                    _ => return Err("quiet must be a number of seconds between 0 and 5".into()),
                }
            }
        }
        "wait_for_control" => check_timeout(&action["timeout"], 3600.0)?,
        "elements" => {
            for key in ["window", "max_elements", "max_depth", "max_text"] {
                if !action[key].is_null() && action[key].as_u64().is_none() {
                    return Err(format!("{key} must be a non-negative integer"));
                }
            }
            for key in ["role", "name"] {
                if !action[key].is_null() && !action[key].is_string() {
                    return Err(format!("{key} must be a string"));
                }
            }
            for key in ["interactive", "tree", "include_hidden", "document"] {
                if !action[key].is_null() && !action[key].is_boolean() {
                    return Err(format!("{key} must be a boolean"));
                }
            }
        }
        "click_element" | "focus_element" | "set_text" => {
            if name == "set_text" {
                if !action["text"].is_string() {
                    return Err("set_text needs text".into());
                }
                if action.get("from_command").is_some() {
                    return Err("set_text does not accept from_command".into());
                }
                Verify::from_param(&action["verify"])?;
            }
            let has_id = action["id"].as_str().is_some_and(|s| !s.trim().is_empty());
            let has_role = action["role"].as_str().is_some_and(|s| !s.trim().is_empty());
            let has_name = action["name"].as_str().is_some_and(|s| !s.trim().is_empty());
            if !has_id && !has_role && !has_name {
                return Err(format!("{name} needs id, or role and/or name"));
            }
            for key in ["index", "window"] {
                if !action[key].is_null() && action[key].as_u64().is_none() {
                    return Err(format!("{key} must be a non-negative integer"));
                }
            }
            check_booleans(action, &["document"])?;
        }
        "wait_for_state" | "select_option" | "scroll_into_view" => {
            check_selector(name, action)?;
            match name {
                "wait_for_state" => {
                    let state = action["state"].as_str().unwrap_or("").trim().to_ascii_lowercase();
                    if !crate::a11y::WAITABLE_STATES.iter().any(|(known, _)| *known == state) {
                        let names: Vec<&str> = crate::a11y::WAITABLE_STATES.iter().map(|(n, _)| *n).collect();
                        return Err(format!("state must be one of {}", names.join(", ")));
                    }
                    if !action["value"].is_null() && !action["value"].is_boolean() {
                        return Err("value must be a boolean".into());
                    }
                    check_booleans(action, &["confirm_renderer"])?;
                    check_timeout(&action["timeout"], 300.0)?;
                }
                "select_option" => match (&action["option"], &action["option_index"]) {
                    (Value::String(_), Value::Null) => {}
                    (Value::Null, index) if index.as_u64().is_some() => {}
                    _ => return Err("select_option needs option (a string) or option_index (an integer), not both".into()),
                },
                _ => {}
            }
        }
        "wait_for_element" => {
            if !action["absent"].is_null() && !action["absent"].is_boolean() {
                return Err("absent must be a boolean".into());
            }
            let has_id = action["id"].as_str().is_some_and(|s| !s.trim().is_empty());
            let has_role = action["role"].as_str().is_some_and(|s| !s.trim().is_empty());
            let has_name = action["name"].as_str().is_some_and(|s| !s.trim().is_empty());
            if !has_id && !has_role && !has_name {
                return Err("wait_for_element needs id, or role and/or name".into());
            }
            if !action["window"].is_null() && action["window"].as_u64().is_none() {
                return Err("window must be a non-negative integer".into());
            }
            check_booleans(action, &["interactive", "include_hidden", "document", "confirm_renderer"])?;
            check_timeout(&action["timeout"], 300.0)?;
        }
        "wait_for_value" => {
            let has_id = action["id"].as_str().is_some_and(|s| !s.trim().is_empty());
            let has_role = action["role"].as_str().is_some_and(|s| !s.trim().is_empty());
            let has_name = action["name"].as_str().is_some_and(|s| !s.trim().is_empty());
            if !has_id && !has_role && !has_name {
                return Err("wait_for_value needs id, or role and/or name".into());
            }
            for key in ["index", "window", "length", "min_length"] {
                if !action[key].is_null() && action[key].as_u64().is_none() {
                    return Err(format!("{key} must be a non-negative integer"));
                }
            }
            for key in ["equals", "not_equals", "contains"] {
                if !action[key].is_null() && !action[key].is_string() {
                    return Err(format!("{key} must be a string"));
                }
            }
            check_booleans(action, &["non_empty", "document", "confirm_renderer"])?;
            let has_cond = !action["equals"].is_null()
                || !action["not_equals"].is_null()
                || !action["contains"].is_null()
                || !action["length"].is_null()
                || !action["min_length"].is_null()
                || action["non_empty"] == true;
            if !has_cond {
                return Err("wait_for_value needs equals, not_equals, contains, length, min_length or non_empty".into());
            }
            check_timeout(&action["timeout"], 300.0)?;
        }
        _ => {}
    }
    Ok(())
}

struct BatchConfig {
    pinned_id: Option<u64>,
    allow_dialogs: bool,
    compact: bool,
    timings: Timings,
}

/// What a batch says about how long its steps took (`timings`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Timings {
    Off,
    /// Each step (`true`).
    Steps,
    /// Sums by action and the slowest steps (`"summary"`): 5000 keys gave 5003 records, nearly 200 KB (round 7).
    Summary,
}

/// How many of the slowest steps a summary names.
const SLOWEST: usize = 5;

/// `timings` of a batch: each step (`index`, `action`, `ms`) and what came at its end (`end`, an action and `ms`), as
/// a list or summed up.
fn timings_reply(mode: Timings, steps: &[(usize, &str, f64)], end: Option<(&str, f64)>) -> Value {
    if mode == Timings::Steps {
        let mut list: Vec<Value> =
            steps.iter().map(|&(index, action, ms)| json!({ "index": index, "action": action, "ms": ms })).collect();
        list.extend(end.map(|(action, ms)| json!({ "action": action, "ms": ms })));
        return json!(list);
    }
    let mut by_action = serde_json::Map::new();
    for &(_, action, ms) in steps {
        let entry = by_action.entry(action).or_insert_with(|| json!({ "count": 0, "ms": 0.0 }));
        entry["count"] = json!(entry["count"].as_u64().unwrap_or(0) + 1);
        entry["ms"] = json!(entry["ms"].as_f64().unwrap_or(0.0) + ms);
    }
    for entry in by_action.values_mut() {
        entry["ms"] = json!((entry["ms"].as_f64().unwrap_or(0.0) * 100.0).round() / 100.0);
    }
    let mut slowest: Vec<&(usize, &str, f64)> = steps.iter().collect();
    slowest.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
    let slowest: Vec<Value> = slowest
        .into_iter()
        .take(SLOWEST)
        .map(|&(index, action, ms)| json!({ "index": index, "action": action, "ms": ms }))
        .collect();
    let mut summary = json!({ "steps": steps.len(), "by_action": by_action, "slowest": slowest });
    if let Some((action, ms)) = end {
        summary["end"] = json!({ "action": action, "ms": ms });
    }
    summary
}

/// Validates every batch-level parameter and every action upfront before executing anything.
fn validate_batch(params: &Value) -> Result<BatchConfig, Value> {
    let Some(actions) = params["actions"].as_array() else {
        return Err(batch_invalid("batch needs actions: a list of {\"action\": NAME, …}", None));
    };
    if !params["screenshot"].is_null() && !params["screenshot"].is_boolean() {
        return Err(batch_invalid("screenshot must be a boolean", None));
    }
    if let Some(scale) = params.get("screenshot_scale").or_else(|| params.get("scale"))
        && !scale.is_null()
    {
        match scale.as_f64() {
            Some(s) if s.is_finite() && (0.25..=1.0).contains(&s) => {}
            _ => return Err(batch_invalid("screenshot_scale must be a number between 0.25 and 1.0", None)),
        }
    }
    if !params["zoom"].is_null() {
        if let Err(err) = check_finite_region(&params["zoom"], "zoom") {
            return Err(batch_invalid(err, None));
        }
        if let Some(arr) = params["zoom"].as_array()
            && arr.iter().any(|v| v.as_f64().is_some_and(|n| n < 0.0))
        {
            return Err(batch_invalid("zoom coordinates must be non-negative", None));
        }
    }
    match &params["settle"] {
        Value::Null | Value::Bool(_) => {}
        Value::String(s) if matches!(s.as_str(), "reaction" | "input" | "none") => {}
        _ => return Err(batch_invalid("settle must be \"reaction\", \"input\" or \"none\"", None)),
    }
    let compact = match &params["compact"] {
        Value::Null => true,
        Value::Bool(b) => *b,
        _ => return Err(batch_invalid("compact must be a boolean", None)),
    };
    let pinned_id = match &params["target_window_id"] {
        Value::Null => None,
        v => match v.as_u64() {
            Some(id) => Some(id),
            None => return Err(batch_invalid("target_window_id must be a non-negative integer", None)),
        },
    };
    let allow_dialogs = match &params["allow_dialogs"] {
        Value::Null => false,
        Value::Bool(b) => *b,
        _ => return Err(batch_invalid("allow_dialogs must be a boolean", None)),
    };
    let timings = match &params["timings"] {
        Value::Null | Value::Bool(false) => Timings::Off,
        Value::Bool(true) => Timings::Steps,
        Value::String(s) if s == "summary" => Timings::Summary,
        _ => return Err(batch_invalid("timings must be true, false or \"summary\"", None)),
    };

    for (index, action) in actions.iter().enumerate() {
        if !action.is_object() {
            return Err(batch_invalid(format!("action {index} must be an object"), Some(index)));
        }
        let name = action["action"].as_str().unwrap_or("");
        if find(name).is_none() || NOT_IN_BATCH.contains(&name) {
            let hint = if matches!(name, "screenshot" | "zoom") { "; end with \"screenshot\": true or \"zoom\" instead" } else { "" };
            return Err(batch_invalid(format!("action {index} ({name:?}) cannot be in a batch{hint}"), Some(index)));
        }
        if !action["optional"].is_null() && !action["optional"].is_boolean() {
            return Err(batch_invalid(format!("action {index} ({name}): optional must be a boolean"), Some(index)));
        }
        if let Some(condition) = action.get("if")
            && let Err(err) = validate_condition(condition)
        {
            return Err(batch_invalid(format!("action {index} ({name}): {err}"), Some(index)));
        }
        if let Err(err) = validate_batch_action(name, action) {
            return Err(batch_invalid(format!("action {index} ({name}): {err}"), Some(index)));
        }
    }
    Ok(BatchConfig { pinned_id, allow_dialogs, compact, timings })
}

/// Returns the index of the first plain-text `type` action in a trailing run of plain `type` actions (with no
/// intervening keys/clicks/commands) when that run totals at least 10 characters, so we capture the browser field's
/// initial `CharacterCount` once right before the run starts.
fn tail_plain_type_start(actions: &[Value]) -> Option<usize> {
    let mut total = 0usize;
    let mut first = None;
    for (idx, action) in actions.iter().enumerate().rev() {
        let name = action["action"].as_str().unwrap_or("");
        if name == "type" && action.get("from_command").is_none() {
            let text = action["text"].as_str().unwrap_or("");
            if text.chars().all(|c| !matches!(c, '\n' | '\r' | '\t')) {
                total = total.saturating_add(text.chars().count());
                first = Some(idx);
                continue;
            }
            break;
        }
        if matches!(
            name,
            "key"
                | "hold_key"
                | "left_click"
                | "double_click"
                | "triple_click"
                | "click_element"
                | "focus_element"
                | "set_text"
                | "select_option"
                | "scroll_into_view"
                | "i3_command"
                | "launch"
                | "wait_for_window"
        ) {
            break;
        }
    }
    (total >= 10).then_some(first).flatten()
}

/// Runs a list of actions, as far as they work, and takes a picture at the end if asked to.
fn batch(session: &str, params: &Value) -> Reply {
    let config = match validate_batch(params) {
        Ok(c) => c,
        Err(reply) => return Ok(reply),
    };
    let actions = params["actions"].as_array().expect("validated above");
    let pinned = config.pinned_id.is_some();
    let allow_dialogs = config.allow_dialogs;
    let compact = config.compact;
    let mut anchor: Option<AnchorWindow> = config.pinned_id.map(|id| AnchorWindow { id, pid: None, is_dialog: false });
    let wants_settled_picture =
        (params["zoom"].is_array() || params["screenshot"] == true) && params["settle"] != "none";
    let baseline_at = wants_settled_picture.then(|| tail_plain_type_start(actions)).flatten();
    let mut browser_baseline: Option<crate::a11y::BrowserFieldBaseline> = None;

    let mut results = Vec::new();
    let mut done_count = 0usize;
    let mut skipped_count = 0usize;
    let mut plain_typed_chars = 0usize;
    // What those were, for the browser field to be compared with (never given out).
    let mut plain_typed_text = String::new();
    let mut focused_is_browser: Option<bool> = None;
    let mut reply = json!({ "success": true });
    // `timings`: each step, from when it began to when the next one began (or the batch's steps ended).
    let mut timings: Vec<(usize, &str, f64)> = Vec::new();
    let mut step: Option<(usize, &str, Instant)> = None;
    for (index, action) in actions.iter().enumerate() {
        let mut action_params = action.clone();
        if let Some(o) = action_params.as_object_mut() {
            o.remove("action");
        }
        let name = action["action"].as_str().unwrap_or("");
        if config.timings != Timings::Off {
            if let Some((index, name, started)) = step.take() {
                timings.push((index, name, millis(started.elapsed())));
            }
            step = Some((index, name, Instant::now()));
        }
        let optional = action_params.as_object_mut().and_then(|o| o.remove("optional")) == Some(Value::Bool(true));
        let condition = action_params.as_object_mut().and_then(|o| o.remove("if"));
        // A step whose condition does not hold is skipped; one that cannot be told (a secret-protected window, the
        // focus outside a pinned batch's window) stops the batch like a failing step.
        let condition_error = match condition.as_ref().map(|c| check_condition(session, c, config.pinned_id, allow_dialogs)) {
            Some(Ok(outcome @ (Condition::False | Condition::TreeIncomplete))) => {
                skipped_count += 1;
                let mut result = if outcome == Condition::False {
                    json!({ "success": true, "skipped": true, "if": false, "reason": "condition_false" })
                } else {
                    json!({ "success": true, "skipped": true, "if": "unknown", "reason": "tree_incomplete" })
                };
                if compact {
                    result["index"] = json!(index);
                    result["action"] = json!(name);
                }
                results.push(result);
                continue;
            }
            Some(Err(reply)) => Some(reply),
            Some(Ok(Condition::Holds)) | None => None,
        };
        let is_secret = name == "type" && action_params.get("from_command").is_some();
        let is_input = INPUT.contains(&name);
        // Return can follow the text only if the next input is more text or Return: else what the field had before
        // need not be read (see `FieldBefore`).
        let next_text = |a: &Value| a["action"] == "type" || (a["action"] == "key" && is_submit(a["text"].as_str().unwrap_or("")));
        let next = actions[index + 1..].iter().find(|a| INPUT.contains(&a["action"].as_str().unwrap_or("")));
        SUBMIT_MAY_FOLLOW.set(next.is_none_or(next_text));

        if baseline_at == Some(index) && focused_is_browser != Some(false) {
            // What the input before did to the field (a selection the text replaces) is in its accessibility tree only
            // once the browser's renderer took it and drew.
            if actions[..index].iter().any(|a| INPUT.contains(&a["action"].as_str().unwrap_or(""))) {
                let _ = to_session(session, json!({ "action": "settle", "settle": "drawn" }));
            }
            browser_baseline = crate::a11y::capture_browser_field_baseline(session);
        }

        if is_secret
            && let Some(a) = anchor
            && let Err(mut err_reply) = check_secret_anchor(session, a, pinned, allow_dialogs)
        {
            reply = json!({ "success": false, "failed_at": index, "error": err_reply["error"], "code": err_reply["code"] });
            if compact {
                err_reply["index"] = json!(index);
                err_reply["action"] = json!(name);
            }
            results.push(err_reply);
            break;
        }
        if is_input && !is_secret {
            action_params["report_focus"] = json!(true);
            if pinned {
                if let Some(a) = anchor {
                    action_params["target_window"] = json!(a.id);
                    if allow_dialogs {
                        action_params["allow_dialogs"] = json!(true);
                        if let Some(pid) = a.pid {
                            action_params["target_pid"] = json!(pid);
                        }
                    }
                }
            } else if let Some(a) = anchor {
                action_params["prev_window"] = json!(a.id);
                if let Some(pid) = a.pid {
                    action_params["prev_pid"] = json!(pid);
                }
                if a.is_dialog {
                    action_params["prev_dialog"] = json!(true);
                }
            }
        } else if let Some(id) = config.pinned_id.filter(|_| A11Y_PINNED.contains(&name)) {
            // Where the focus is, among the window and (allow_dialogs) its dialogs: never the window behind a dialog.
            action_params["pinned_window"] = json!(id);
            action_params["allow_dialogs"] = json!(allow_dialogs);
        }

        let mut result = match condition_error {
            Some(reply) => reply,
            None => run(session, name, &action_params).unwrap_or_else(|failure| failure.reply()),
        };
        let reported_focus = result.as_object_mut().and_then(|o| o.remove("_focused"));
        let ok = result["success"] == true;
        // An optional step that found nothing, or nothing in time: the batch goes on.
        let skipped = !ok && optional && matches!(result["code"].as_str(), Some("not_found" | "timeout"));
        if skipped {
            result["skipped"] = json!(true);
            skipped_count += 1;
        }
        if ok {
            done_count += 1;
            if let Some(focused) = reported_focus
                && let Some(id) = focused["id"].as_u64()
            {
                let pid = focused["pid"].as_u64().map(|p| p as u32);
                let is_dialog = focused["dialog"] == true;
                focused_is_browser = Some(focused["browser"] == true);
                if pinned {
                    if let Some(a) = &mut anchor
                        && a.id == id
                        && a.pid.is_none()
                    {
                        a.pid = pid;
                    }
                } else {
                    anchor = Some(AnchorWindow { id, pid, is_dialog });
                }
            }
            if !pinned {
                match name {
                    "wait_for_window" => {
                        if result["window"]["focused"] == true
                            && let Some(id) = result["window"]["id"].as_u64()
                        {
                            focused_is_browser = Some(crate::domain::is_browser_app_id(result["window"]["app_id"].as_str()));
                            anchor = Some(AnchorWindow {
                                id,
                                pid: result["window"]["pid"].as_u64().map(|p| p as u32),
                                is_dialog: result["window"]["dialog"] == true || result["window"]["floating"] == true,
                            });
                        } else {
                            anchor = None;
                            focused_is_browser = None;
                        }
                    }
                    "expect_focus" => {
                        if let Some(id) = result["focused"]["id"].as_u64() {
                            focused_is_browser = Some(crate::domain::is_browser_app_id(result["focused"]["app_id"].as_str()));
                            anchor = Some(AnchorWindow {
                                id,
                                pid: result["focused"]["pid"].as_u64().map(|p| p as u32),
                                is_dialog: result["focused"]["dialog"] == true || result["focused"]["floating"] == true,
                            });
                        }
                    }
                    "i3_command" | "launch" | "wait_for_idle" => {
                        anchor = None;
                        focused_is_browser = None;
                    }
                    "click_element" | "focus_element" | "set_text"
                        if action_params.get("window").is_some_and(|w| !w.is_null()) =>
                    {
                        anchor = None;
                        focused_is_browser = None;
                    }
                    _ => {}
                }
            } else if matches!(name, "wait_for_window" | "expect_focus") {
                let win = if name == "wait_for_window" { &result["window"] } else { &result["focused"] };
                if let Some(app_id) = win["app_id"].as_str() {
                    focused_is_browser = Some(crate::domain::is_browser_app_id(Some(app_id)));
                }
            }
            if name == "type" && !is_secret {
                let text = action_params["text"].as_str().unwrap_or("");
                if text.chars().all(|c| !matches!(c, '\n' | '\r' | '\t')) {
                    plain_typed_chars = plain_typed_chars.saturating_add(text.chars().count());
                    plain_typed_text.push_str(text);
                } else {
                    plain_typed_chars = 0;
                    plain_typed_text.clear();
                }
            } else if matches!(
                name,
                "key"
                    | "hold_key"
                    | "left_click"
                    | "double_click"
                    | "triple_click"
                    | "click_element"
                    | "focus_element"
                    | "set_text"
                    | "select_option"
                    | "scroll_into_view"
                    | "i3_command"
                    | "launch"
                    | "wait_for_window"
            ) {
                plain_typed_chars = 0;
                plain_typed_text.clear();
            }
        }
        let keep_in_compact = !ok || !only_confirms(name, &result);
        if !compact {
            results.push(result);
        } else if keep_in_compact {
            if let Some(obj) = result.as_object_mut() {
                obj.insert("index".into(), json!(index));
                obj.insert("action".into(), json!(name));
            }
            results.push(result);
        }
        if !ok && !skipped {
            let failed = results.last().expect("pushed on failure");
            reply = json!({ "success": false, "failed_at": index, "error": failed["error"], "code": failed["code"] });
            break;
        }
    }
    if let Some((index, name, started)) = step.take() {
        timings.push((index, name, millis(started.elapsed())));
    }
    let end_started = Instant::now();
    reply["done"] = json!(done_count);
    if skipped_count > 0 {
        reply["skipped"] = json!(skipped_count);
    }
    if compact {
        reply["compact"] = json!(true);
        reply["total"] = json!(actions.len());
    }
    reply["results"] = json!(results);
    let gave_input = actions.iter().any(|a| INPUT.contains(&a["action"].as_str().unwrap_or("")));
    // The picture shows how far it got, also after a failure; not while a page a secret was typed into is shown.
    let mut picture_request = match (&params["zoom"], params["screenshot"] == true) {
        (region @ Value::Array(_), _) => Some(json!({ "action": "zoom", "region": region })),
        (_, true) => {
            let mut shot = json!({ "action": "screenshot" });
            if let Some(scale) = params.get("screenshot_scale").or_else(|| params.get("scale")) {
                shot["scale"] = scale.clone();
            }
            Some(shot)
        }
        _ => None,
    };
    // When a batch stops because its target window closed or lost focus, capture a screenshot unless explicitly disabled.
    if picture_request.is_none()
        && params.get("screenshot") != Some(&Value::Bool(false))
        && matches!(reply["code"].as_str(), Some("window_gone" | "focus_changed"))
    {
        let mut shot = json!({ "action": "screenshot" });
        if let Some(scale) = params.get("screenshot_scale").or_else(|| params.get("scale")) {
            shot["scale"] = scale.clone();
        }
        picture_request = Some(shot);
    }
    let mode = match &params["settle"] {
        mode @ Value::String(_) => mode.clone(),
        _ => json!(true),
    };
    let picture_request = picture_request.filter(|_| reply["code"] != "no_session");
    let end_action = match &picture_request {
        Some(request) => Some(if request["action"] == "zoom" { "zoom" } else { "screenshot" }),
        None => (gave_input && reply["success"] == true).then_some("sync"),
    };
    if let Some(mut request) = picture_request {
        let mut unsettled_reason: Option<&'static str> = None;
        let mut skip_settle = false;
        let mut extra_wait_ms = 0u64;
        let mut pre_settled: Option<Value> = None;
        if reply["success"] == true
            && mode != "none"
            && focused_is_browser == Some(true)
            && plain_typed_chars >= 10
            && let Some(baseline) = browser_baseline.as_ref()
        {
            use crate::a11y::BrowserTypedOutcome;
            let budget = if plain_typed_chars < 100 {
                Duration::from_millis(800)
            } else {
                Duration::from_millis((1000 + (plain_typed_chars as u64) / 2).min(4000))
            };
            if plain_typed_chars < 100 {
                // Non-backlogged browser typing (e.g. 10-50 chars): settle normally first (~50 ms for `input`),
                // then immediately check AT-SPI CharacterCount against pre-type baseline (~1 ms cached). If already
                // caught up, capture at once with zero extra wait; if behind, poll (breaking quickly on stall).
                let s = to_session(session, json!({ "action": "settle", "settle": mode, "text_check": true }))?;
                if s["success"] == true {
                    let pre_waited = s["waited_ms"].as_u64().unwrap_or(0);
                    let started = Instant::now();
                    let outcome =
                        crate::a11y::confirm_browser_typed(session, baseline, &plain_typed_text, budget, false, pre_waited);
                    let confirm_ms = started.elapsed().as_millis() as u64;
                    match outcome {
                        BrowserTypedOutcome::CaughtUp { waited: false } => {
                            pre_settled = Some(s);
                            extra_wait_ms = confirm_ms;
                        }
                        BrowserTypedOutcome::CaughtUp { waited: true } => {
                            extra_wait_ms = s["waited_ms"].as_u64().unwrap_or(0).saturating_add(confirm_ms);
                            request["renderer_caught_up"] = json!(true);
                            request["settle_from_now"] = json!(true);
                        }
                        BrowserTypedOutcome::Stalled | BrowserTypedOutcome::Unavailable => {
                            pre_settled = Some(s);
                            extra_wait_ms = confirm_ms;
                            unsettled_reason = Some("text_unconfirmed");
                        }
                        BrowserTypedOutcome::TimedOut => {
                            pre_settled = Some(s);
                            extra_wait_ms = confirm_ms;
                            unsettled_reason = Some("renderer_busy");
                        }
                    }
                }
            } else {
                let started = Instant::now();
                let outcome = crate::a11y::confirm_browser_typed(session, baseline, &plain_typed_text, budget, true, 0);
                extra_wait_ms = started.elapsed().as_millis() as u64;
                match outcome {
                    BrowserTypedOutcome::CaughtUp { waited } => {
                        request["renderer_caught_up"] = json!(true);
                        if waited {
                            request["settle_from_now"] = json!(true);
                        }
                    }
                    BrowserTypedOutcome::Stalled => {
                        unsettled_reason = Some("text_unconfirmed");
                        skip_settle = true;
                    }
                    BrowserTypedOutcome::TimedOut => {
                        unsettled_reason = Some("renderer_busy");
                        skip_settle = true;
                    }
                    BrowserTypedOutcome::Unavailable => {
                        // Without AT-SPI confirmation, do NOT set renderer_caught_up: let ri3's backlog guard decide.
                    }
                }
            }
        }
        request["settle"] = if pre_settled.is_some() || skip_settle { json!("none") } else { mode.clone() };
        let shot = picture(session, request.clone())?;
        // The app went away with input it never took: the batch did not do what it was for.
        if let Some(note) = pre_settled
            .as_ref()
            .and_then(|s| s.get("window_gone"))
            .or_else(|| shot.get("window_gone"))
            .filter(|note| note.is_string())
        {
            gone_at_the_end(&mut reply, actions.len(), note);
        }
        if let Some(settled_reply) = pre_settled.filter(|_| shot["success"] == true) {
            reply["settled"] = settled_reply.get("settled").cloned().unwrap_or(json!(false));
            for key in ["input_acked", "settle_reason", "waited_ms"] {
                if let Some(value) = settled_reply.get(key) {
                    reply[key] = value.clone();
                }
            }
            for key in ["width", "height", "png", "redacted"] {
                if let Some(value) = shot.get(key) {
                    reply[key] = value.clone();
                }
            }
            if extra_wait_ms > 0 {
                let prev = reply["waited_ms"].as_u64().unwrap_or(0);
                reply["waited_ms"] = json!(prev.saturating_add(extra_wait_ms));
            }
            if let Some(reason) = unsettled_reason {
                reply["settled"] = json!(false);
                reply["settle_reason"] = json!(reason);
            }
        } else if shot["success"] == true && (shot.get("settled").is_some() || mode == "none" || skip_settle) {
            reply["settled"] = shot.get("settled").cloned().unwrap_or(json!(false));
            for key in ["input_acked", "settle_reason", "waited_ms", "width", "height", "png", "redacted"] {
                if let Some(value) = shot.get(key) {
                    reply[key] = value.clone();
                }
            }
            if extra_wait_ms > 0 {
                let prev = reply["waited_ms"].as_u64().unwrap_or(0);
                reply["waited_ms"] = json!(prev.saturating_add(extra_wait_ms));
            }
            if let Some(reason) = unsettled_reason {
                reply["settled"] = json!(false);
                reply["settle_reason"] = json!(reason);
            }
        } else if shot["success"] == true {
            // Older ri3 that does not settle on its own.
            reply["settled"] = json!(settle(session)?);
            let shot = picture(session, request)?;
            if shot["success"] == true {
                for key in ["input_acked", "settle_reason", "waited_ms", "width", "height", "png", "redacted"] {
                    if let Some(value) = shot.get(key) {
                        reply[key] = value.clone();
                    }
                }
            } else {
                reply["picture_error"] = shot["error"].clone();
                reply["picture_code"] = shot["code"].clone();
            }
        } else {
            reply["picture_error"] = shot["error"].clone();
            reply["picture_code"] = shot["code"].clone();
        }
        // A reason is only for a picture that did not settle.
        if reply["settled"] == true
            && let Some(reply) = reply.as_object_mut()
        {
            reply.remove("settle_reason");
        }
    } else if gave_input && reply["success"] == true {
        // Without a picture: the apps took everything, or the batch says why not.
        let sync = to_session(session, json!({ "action": "sync" }))?;
        if sync["success"] != true && sync["code"] != "unknown_action" {
            let note = sync["error"].clone();
            gone_at_the_end(&mut reply, actions.len(), &note);
            reply["code"] = sync["code"].clone();
        } else if sync["success"] == true {
            for key in ["input_acked", "waited_ms"] {
                if let Some(value) = sync.get(key) {
                    reply[key] = value.clone();
                }
            }
        }
    }
    if config.timings != Timings::Off {
        let end = end_action.map(|action| (action, millis(end_started.elapsed())));
        reply["timings"] = timings_reply(config.timings, &timings, end);
    }
    Ok(reply)
}

/// A duration in milliseconds, to a hundredth.
pub fn millis(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 100_000.0).round() / 100.0
}

/// The batch failed after its last action: the app did not take all of it.
fn gone_at_the_end(reply: &mut Value, len: usize, note: &Value) {
    if reply["success"] != true {
        reply["window_gone"] = note.clone();
        return;
    }
    let last = len.saturating_sub(1);
    reply["success"] = json!(false);
    reply["failed_at"] = json!(last);
    reply["done"] = json!(last);
    reply["code"] = json!("window_gone");
    reply["error"] = note.clone();
}

/// Waits a moment for what becomes of a program: windows, or a failure.
fn follow_launch(session: &str, id: u64) -> Reply {
    let started = Instant::now();
    let mut ended: Option<Instant> = None;
    loop {
        let mut status = to_session(session, json!({ "action": "launch_status", "launch": id }))?;
        if status["success"] != true {
            return Ok(status);
        }
        let exit_status = status["exit_status"].as_i64();
        let output = status["output"].take();
        if let Some(code) = exit_status.filter(|code| *code != 0) {
            let reason = output.as_str().and_then(|text| text.trim_end().lines().last()).unwrap_or("it said nothing");
            let error = format!("the command failed with exit status {code}: {reason}");
            return Ok(json!({ "success": false, "error": error, "code": "command_failed", "exit_status": code, "output": output }));
        }
        if status["windows"].as_array().is_some_and(|windows| !windows.is_empty()) {
            return Ok(json!({ "success": true, "windows": status["windows"] }));
        }
        // Programs it left in the background may still open one.
        if exit_status.is_some() && status["background"] != true {
            ended.get_or_insert_with(Instant::now);
        }
        if started.elapsed() >= LAUNCH || ended.is_some_and(|at| at.elapsed() >= HANDED_OVER) {
            let running = ended.is_none();
            return Ok(json!({ "success": true, "windows": [], "running": running, "output": output }));
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_only_take_actions_they_can_run() {
        let rejected = |actions: Value| batch("nowhere", &json!({ "actions": actions })).unwrap()["failed_at"].clone();
        assert_eq!(rejected(json!([{ "action": "key", "text": "a" }, { "action": "screenshot" }])), 1);
        assert_eq!(rejected(json!([{ "action": "batch" }])), 0);
        assert_eq!(rejected(json!([{ "text": "a" }])), 0);
        // Valid ones are run, which needs a session.
        assert_eq!(batch("nowhere", &json!({ "actions": [{ "action": "wait", "duration": 0 }, { "action": "key", "text": "a" }] }))
            .unwrap()["code"], "no_session");
    }

    #[test]
    fn batch_validates_all_params_before_running() {
        let bad = |p: Value| batch("nowhere", &p).unwrap();
        let r = bad(json!({ "actions": [{ "action": "key", "text": "a" }], "screenshot": true, "screenshot_scale": 0.2 }));
        assert_eq!((r["success"].as_bool(), r["code"].as_str(), r["done"].as_u64()), (Some(false), Some("invalid_params"), Some(0)));
        let r = bad(json!({ "actions": [{ "action": "key", "text": "a" }], "settle": "fast" }));
        assert_eq!(r["code"], "invalid_params");
        let r = bad(json!({ "actions": [{ "action": "key", "text": "a" }, { "action": "scroll", "scroll_direction": "diagonal" }] }));
        assert_eq!((r["code"].as_str(), r["failed_at"].as_u64(), r["done"].as_u64()), (Some("invalid_params"), Some(1), Some(0)));
        let r = bad(json!({ "actions": [{ "action": "key", "text": "a" }], "compact": "yes" }));
        assert_eq!(r["code"], "invalid_params");
        let r = bad(json!({ "actions": [{ "action": "key", "text": "a" }], "zoom": [0, 0, -1, 10] }));
        assert_eq!(r["code"], "invalid_params");
        // repeat > 100 and duration > 60 are accepted and clamped on execution (matching standalone actions).
        assert!(validate_batch(&json!({ "actions": [{ "action": "key", "text": "Right", "repeat": 250 }] })).is_ok());
        assert!(validate_batch(&json!({ "actions": [{ "action": "wait", "duration": 120.0 }] })).is_ok());
        assert!(validate_batch(&json!({ "actions": [{ "action": "hold_key", "text": "Shift_L", "duration": 90.0 }] })).is_ok());
        assert_eq!(bad(json!({ "actions": [{ "action": "key", "text": "Right", "repeat": -1 }] }))["code"], "invalid_params");
        assert_eq!(bad(json!({ "actions": [{ "action": "wait", "duration": -1.0 }] }))["code"], "invalid_params");
    }

    #[test]
    fn new_steps_are_checked_before_running() {
        let bad = |actions: Value| validate_batch(&json!({ "actions": actions })).err().map(|r| r["code"].clone());
        let invalid = Some(json!("invalid_params"));
        assert_eq!(bad(json!([{ "action": "wait_for_state", "role": "button", "state": "shiny" }])), invalid);
        assert_eq!(bad(json!([{ "action": "wait_for_state", "state": "checked" }])), invalid);
        assert_eq!(bad(json!([{ "action": "wait_for_state", "role": "check box", "state": "checked", "value": "no" }])), invalid);
        assert_eq!(bad(json!([{ "action": "select_option", "role": "combo box" }])), invalid);
        assert_eq!(bad(json!([{ "action": "select_option", "role": "combo box", "option": "a", "option_index": 1 }])), invalid);
        assert_eq!(bad(json!([{ "action": "key", "text": "a", "optional": 1 }])), invalid);
        assert_eq!(bad(json!([{ "action": "wait_for_element", "role": "dialog", "absent": "yes" }])), invalid);
        assert!(validate_batch(&json!({ "actions": [
            { "action": "wait_for_state", "role": "check box", "state": "checked", "value": false },
            { "action": "select_option", "role": "combo box", "option_index": 2 },
            { "action": "scroll_into_view", "id": "1.2/3" },
            { "action": "wait_for_element", "role": "dialog", "absent": true, "optional": true },
        ] })).is_ok());
    }

    #[test]
    fn confirm_renderer_is_a_boolean_of_the_waits() {
        let bad = |actions: Value| validate_batch(&json!({ "actions": actions })).err().map(|r| r["code"].clone());
        let invalid = Some(json!("invalid_params"));
        assert_eq!(bad(json!([{ "action": "wait_for_value", "role": "status", "equals": "K5", "confirm_renderer": "yes" }])), invalid);
        assert_eq!(bad(json!([{ "action": "wait_for_state", "role": "button", "state": "enabled", "confirm_renderer": 1 }])), invalid);
        assert_eq!(bad(json!([{ "action": "wait_for_element", "role": "dialog", "confirm_renderer": "true" }])), invalid);
        assert!(validate_batch(&json!({ "actions": [
            { "action": "wait_for_value", "role": "status", "length": 5, "confirm_renderer": true },
            { "action": "wait_for_state", "role": "button", "state": "enabled", "confirm_renderer": false },
            { "action": "wait_for_element", "role": "dialog", "absent": true, "confirm_renderer": true },
        ] })).is_ok());
        for name in ["wait_for_value", "wait_for_state", "wait_for_element"] {
            assert!(((find(name).unwrap().params)())["confirm_renderer"].is_object(), "{name} offers confirm_renderer");
        }
    }

    #[test]
    fn shortcuts_are_keys_with_ctrl_alt_or_super() {
        for combo in ["ctrl+l", "Ctrl+T", "alt+d", "ctrl+shift+n", "super+Return", "control+k"] {
            assert!(is_shortcut(combo), "{combo}");
        }
        for combo in ["Return", "shift+Tab", "a", "ctrl", "F6"] {
            assert!(!is_shortcut(combo), "{combo}");
        }
    }

    #[test]
    fn shortcuts_of_the_address_bar() {
        for combo in ["ctrl+l", "Ctrl+T", "alt+d", "control+L"] {
            assert!(focuses_address_bar(combo), "{combo}");
        }
        for combo in ["l", "ctrl+f", "ctrl+shift+l", "ctrl+k"] {
            assert!(!focuses_address_bar(combo), "{combo}");
        }
    }

    #[test]
    fn conditions_and_document_are_checked_before_running() {
        let bad = |actions: Value| validate_batch(&json!({ "actions": actions })).err().map(|r| r["code"].clone());
        let invalid = Some(json!("invalid_params"));
        let click = |condition: Value| json!([{ "action": "click_element", "name": "Accept", "if": condition }]);
        assert_eq!(bad(click(json!("cookies"))), invalid);
        assert_eq!(bad(click(json!({}))), invalid);
        assert_eq!(bad(click(json!({ "element": { "role": "button" }, "absent": { "role": "dialog" } }))), invalid);
        assert_eq!(bad(click(json!({ "element": {} }))), invalid);
        assert_eq!(bad(click(json!({ "element": { "role": "button" }, "timeout": -1 }))), invalid);
        assert_eq!(bad(click(json!({ "element": { "role": "button", "absent": true } }))), invalid);
        assert_eq!(bad(click(json!({ "element": { "role": "button", "document": "yes" } }))), invalid);
        assert_eq!(bad(click(json!({ "window": {} }))), invalid);
        assert_eq!(bad(click(json!({ "element": { "role": "button" }, "unless": true }))), invalid);
        assert_eq!(bad(json!([{ "action": "set_text", "role": "entry", "text": "a", "document": 1 }])), invalid);
        assert_eq!(bad(json!([{ "action": "wait_for_value", "role": "entry", "equals": "a", "document": "no" }])), invalid);
        assert!(validate_batch(&json!({ "actions": [
            { "action": "click_element", "name": "Accept", "if": { "element": { "role": "button", "name": "Accept", "document": true }, "timeout": 2 } },
            { "action": "key", "text": "Escape", "if": { "absent": { "role": "dialog" } } },
            { "action": "type", "text": "x", "if": { "window": { "title": "Save As", "focused": true } } },
            { "action": "wait_for_value", "role": "entry", "equals": "a", "document": true },
            { "action": "scroll_into_view", "name": "Far", "document": true },
        ] })).is_ok());
    }

    #[test]
    fn compact_results_leave_out_only_confirmations() {
        assert!(validate_batch(&json!({ "actions": [] })).unwrap().compact);
        assert!(!validate_batch(&json!({ "actions": [], "compact": false })).unwrap().compact);
        let ok = json!({ "success": true });
        assert!(only_confirms("key", &ok) && only_confirms("i3_command", &ok) && only_confirms("wait_for_change", &ok));
        assert!(!only_confirms("wait_for_idle", &json!({ "success": true, "idle": false })));
        assert!(!only_confirms("wait_for_idle", &json!({ "success": true, "renderer_unconfirmed": true })));
        assert!(!only_confirms("wait_for_value", &ok) && !only_confirms("click_element", &ok) && !only_confirms("windows", &ok));
    }

    #[test]
    fn required_parameters_exist() {
        for action in ACTIONS {
            let params = (action.params)();
            assert!(action.required.iter().all(|name| params.get(name).is_some()), "{}", action.name);
        }
    }
}
