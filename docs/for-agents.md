# You are in a ri3 session

This guide is for AI agents (and scripts) that look at the desktop they run on. It comes with the ri3 that runs here
and matches its version.

**ri3 is a Wayland compositor that behaves like the i3 window manager.** It reads i3's config, takes i3's commands and
speaks i3's IPC protocol, so what you know about i3 4.25 applies to windows, workspaces, bindings and the bar. It is
*not* i3 (there is no X server behind the screen) and not sway (no `swaymsg`, no `get_inputs`), though its monitor and
input settings use sway's syntax.

How to tell: `XDG_CURRENT_DESKTOP=ri3`, and `i3-msg -t get_version` says `4.25.1 (ri3 …)`. `I3SOCK` and `WAYLAND_DISPLAY`
are set in everything ri3 starts. From outside (ssh, cron) find them:

    export I3SOCK=$(ls "${XDG_RUNTIME_DIR}"/ri3/ipc-socket.* | head -1)
    export WAYLAND_DISPLAY=wayland-1      # the suffix of ${XDG_RUNTIME_DIR}/ri3/bin-wayland-1
    export PATH="${XDG_RUNTIME_DIR}/ri3/bin-${WAYLAND_DISPLAY}:${PATH}"

## Somebody is sitting at this screen

Focus, keyboard, pointer and clipboard are the user's. `focus`, `workspace`, opening windows and typing with `wtype`
interrupt them, so do that only if it is what they asked for. Looking (`get_tree`, `grim`) disturbs nobody, but shows
their private windows.

**To operate an app or a browser yourself, use an agent session**: a desktop of your own (1280x800) with its own pointer,
keyboard focus, clipboard and windows. The user sees it as one window among theirs, can move it out of the way and can
step in. It looks the same to you whatever they do with that window, also while nobody sees it.

    ri3-agent session start NAME                    # also finds a running one; pick a name for the task
    export RI3_AGENT_SESSION=NAME
    ri3-agent launch chromium https://example.com   # its own browser profile, kept for this NAME. Prints the window it
                                                    # opened, or why it failed
    ri3-agent screenshot                            # prints the path of a PNG to look at (--scale 0.5 for a smaller preview)
    ri3-agent elements --interactive                # UI elements (id, role, name, states, rect) from AT-SPI
    ri3-agent click_element --role button --name "Sign in"   # click by accessibility role/name or short id
    ri3-agent focus_element --role "password text"  # move keyboard focus to a field by role/name or id
    ri3-agent set_text --name "Username" --text alice        # replace text in a non-password field
    ri3-agent left_click 640 400                    # pixels of the full 1280x800 screenshot
    ri3-agent type 'some text'                      # any text, emoji included
    ri3-agent type --command --expect-domain github.com --expect-password \
        op read op://Private/GitHub/password        # a secret, only into a page of that domain (see below)
    ri3-agent key ctrl+l
    ri3-agent windows
    ri3-agent expect_focus --title 'Editor'         # fail with focus_changed if another window has the focus (--window-id ID too)
    ri3-agent wait_for_window --title 'Save As' --focused --timeout 3
    ri3-agent wait_for_change 400 200 800 600 --timeout 3   # until pixels in this region change: always give one
    ri3-agent wait_for_idle                         # until the focused window took all input and stopped drawing
    ri3-agent wait_for_element --role button --name 'Submit' --timeout 5  # until an AT-SPI element appears
    ri3-agent wait_for_element --role dialog --name 'Cookies' --absent    # until none is left
    ri3-agent wait_for_value --role entry --name 'editor' --min-length 100 --timeout 5  # until text/value matches
    ri3-agent wait_for_state --role button --name 'Next' --state enabled  # checked, selected, expanded, … (--value false)
    ri3-agent select_option --role 'combo box' --name 'Country' --option Poland   # a dropdown, without opening it
    ri3-agent scroll_into_view --role button --name 'Accept'                # until it is on the screen; prints its rect
    ri3-agent i3_command '[class="foot"] focus'     # i3 commands for the windows in your session, not for the user's
    echo '{"actions": [{"action": "key", "text": "ctrl+s"},
                       {"action": "wait_for_window", "title": "Save As", "focused": true, "timeout": 3},
                       {"action": "expect_focus", "title": "Save As"},
                       {"action": "type", "text": "out.txt\n"}],
           "screenshot": true}' | ri3-agent batch  # multi-step flow in one call, ending with a settled screenshot
    ri3-agent session stop NAME                     # when you are done; closes everything in it

- **Work fastest with large `batch` calls.** The server itself answers in milliseconds, while each separate MCP tool
  call pays a full harness and model round trip (often a few seconds per call). Combine multi-step flows into one
  `batch` ending with `screenshot: true` or `zoom`: it validates every batch option and action upfront before running
  anything (bad `screenshot_scale`, unknown actions or invalid parameters fail immediately with `invalid_params` and
  `done: 0`), runs dozens or thousands of steps on one connection, and takes a single settled picture at the end. Its
  `results` are compact unless you pass `"compact": false`: counts (`done`, `total`), what inspections and waits
  found, errors and skipped steps, without the plain successes of input actions, `expect_focus`, `wait_for_change`,
  `wait_for_idle` and `i3_command`. With `"timings": true` it also gives `timings`, how long each step took (`{"index",
  "action", "ms"}`, skipped ones too) and then the picture or the wait for the apps at its end (`{"action": "screenshot"
  | "zoom" | "sync", "ms"}`); for many steps `"timings": "summary"` gives instead `{"steps", "by_action": {ACTION:
  {"count", "ms"}}, "slowest": [the five slowest steps], "end": {"action", "ms"}}`, a few hundred bytes for thousands of
  keys. Every MCP reply says how long the call took in `elapsed_ms`. Use `wait_for_window` (`window_id`, `title` and/or `app_id`, exact or with
  `"regex": true`, optional `"focused": true` and `"timeout"`), `expect_focus` (accepts `window_id`, `title` and/or
  `app_id`; stops with `focus_changed`), `wait_for_change`, `wait_for_idle`, `wait_for_element`, `wait_for_value` and
  `wait_for_state` inside the batch instead of splitting into extra turns. A step with `"optional": true` that fails
  with `not_found` or `timeout` is skipped (`"skipped": true` in its result, `skipped` counts them) and the batch goes
  on, for what may or may not be there: `[{"action": "click_element", "role": "button", "name": "Accept cookies",
  "optional": true}, …]`. Any other failure still stops it. A step with `"if"` runs only when its condition holds, now
  or within `"timeout"` seconds (default 0), and is skipped otherwise (`"skipped": true, "if": false, "reason":
  "condition_false"`): `{"element":
  {…}}` (an element like that is there: `role`, `name`, `id`, `window`, `document`, `interactive`, `include_hidden`),
  `{"absent": {…}}` (none is left: the whole tree searched) or `{"window": {…}}` (a window like that is open:
  `window_id`, `title`, `app_id`, `regex`, `focused`). Unlike `optional`, a step whose condition holds and that fails
  stops the batch: `{"action": "click_element", "name": "Accept all", "if": {"element": {"role": "dialog", "name":
  "Cookies"}, "timeout": 2}}`. Where the accessibility tree is too large to be searched in full (a long article), an
  element that was not found may still be in what was not read, and one that was not found does not prove it gone: such
  a step is skipped with `"if": "unknown", "reason": "tree_incomplete"`, not taken as false (look with `elements`, or
  give the element a `role` and `name` that are on the screen). In a browser a `role` avoids that: all elements of the
  role (up to 500) are asked of it at once, so then it is known whether there is one, also on a long article. A condition that cannot be checked otherwise
  (`secret_protected`, the focus outside a pinned window) stops the batch.
- **Batches stop if the window receiving input disappears.** By default, if the window that received previous input in
  a `batch` closes or crashes before a later input action, the batch stops immediately with `window_gone` and captures
  a screenshot (unless `"screenshot": false` was given) so nothing leaks into another window. Clean closure of a dialog
  or same-process child window (such as Save As closing on Return and returning focus to the main window) and normal
  focus switches to another existing or newly opened window (e.g. clicking another window, pressing a shortcut that
  opens a terminal or new window, or `i3_command focus left`) do not stop the batch: subsequent input goes to the newly
  focused window and tracks its liveness. Pass `"target_window_id": ID` to strictly pin the whole batch (both keyboard
  focus and pointer coordinates) to one window (any focus or pointer target outside it stops with `focus_changed`, plus
  a screenshot), and `"allow_dialogs": true` alongside `target_window_id` to permit focus and pointer actions on a
  dialog of that window: one of its process that names it as its parent, also through another dialog (the question a
  Save As asks), as `windows` shows in `transient_for`. Another window of the same app is not that window, and its
  dialogs are not its dialogs. Accessibility actions in such a batch (`click_element`, `set_text`, `wait_for_value` …)
  go to the window with the focus, the pinned one or its dialog: `set_text` by role in a Save As dialog fills the
  dialog's field, never the document behind it. An element (by id or `window`) in another window, or one they would
  act on while another window has the focus, fails with `focus_changed` and nothing is done. Where the accessibility
  tree cannot tell that window apart from another of its app (two with the same title), they fail with
  `ambiguous_window`; a window whose tree names it with more than its title (Chromium's "… (Incognito)") is told
  apart where nothing else of its app is named like it.
- **Give `wait_for_change` the region where the result will appear** (`"region": [x0, y0, x1, y1]`: the search
  results, the status line, the list that fills). Without one any change on the screen counts, also a blinking text
  cursor or a hover effect, so it returns after a few milliseconds and tells you nothing.
- `wait_for_idle` waits until the window with the focus has taken all your input and drew nothing for 0.25 s (`quiet`
  in seconds for another time, `timeout` 5 s by default; after a large input burst it adapts its quiet period to the
  window's frame and text-input cadence). Put it before a key that submits something an app checks in the background, or
  after opening a heavy dialog. Return right after `type` (a `key` Return or a line end at the end of the text) does
  that on its own in dialogs: GTK's file chooser ignores Return for ~0.2 s after a name was typed. In a browser it waits
  until the text field with the focus shows exactly what it should then (at most 2 s): what it had before with the text
  in place of its selection or at its text cursor, or what `set_text` set; in the address bar also with a suggestion it
  completed after the text, selected (Return takes it, as it does for you). If it does not, Return is not pressed and
  it fails with `text_unconfirmed`, saying what the field shows: the keys went elsewhere, or the field did not take all
  of them or changed them. A field of digits only that dropped the comma of `12,34` or the sign and point of `-27.50`,
  one with `maxlength` that dropped the last character, or a page that stops keys: all refused. A full field that
  dropped `123` does not count as showing it because it has `123` already. Look, and type it again as the field takes
  it. A field that formats what it takes (a phone number `(123) 456-7890` from `1234567890`, a card number in groups)
  passes only with `"verify": "formatted"` on the `type` (or `set_text`): it may add spaces, brackets, and separators
  (`- . , / :`) between letters or digits, and change their case, but every character typed has to be there in its
  order, so type the digits without separators. `"verify": false` does not check at all. What pressed Return says how
  the field was checked in `verified`: `exact`, `formatted`, `contains` (the focus came to the field only while typing,
  so what it had before is not known: it contains the text), `unreadable` (there was no text to read, e.g. keys a page
  takes itself, or a window a secret was typed into: not checked) or `skipped` (`verify: false`); after Ctrl+L, Alt+D
  or Ctrl+T it is `text_unconfirmed` too where no text field has the focus, as the text was meant for the address bar;
  outside a browser
  there is none. A compact batch keeps such a step in `results` unless it was `exact` or `skipped`. After
  many keys into a browser it also waits for its renderer as a picture does (below, at most 2 s); if that was not enough
  it says `"renderer_unconfirmed": true`, and the next picture does too, at once: the 2 s are for those keys, whoever
  waited them out (`wait_for_idle` or a picture), and only keys after them are waited for anew.
- A browser gives a key to its page first and acts on a shortcut of its own (Ctrl+L, Ctrl+T, Ctrl+F) only once the page
  let it pass; text typed at once would go into the page. `type` right after a key with Ctrl, Alt or Super into a
  browser waits until it acted on it (it drew the change and then nothing for 0.03 s, at most 1 s).
- Input goes at the pace of the app: a batch of a thousand keys takes as long as the app needs for them, and no app
  loses keys or its connection. If the window goes away before it took your input (its app crashed or exited while more
  input remained), the batch stops with `window_gone` and the picture shows what is left.
- Screenshots wait for the screen to settle after the last action and report separate status fields: `input_acked`
  (whether the app confirmed the input), `settled` (whether the picture stabilized), `settle_reason` (only when
  `settled` is `false`, e.g. `still_drawing`, `renderer_busy`, `renderer_unconfirmed`, `text_unconfirmed`,
  `input_unacked`, `settle_none`), and `waited_ms` (how long it waited). For small actions, `"reaction"` (default)
  waits ~260 ms after the app took the input plus ~80 ms of stillness, while `"input"` waits ~50 ms plus ~40 ms
  (`"none"` takes the picture at once with `settled: false`). A multi-process browser like Chromium confirms input in
  its browser process while its renderer may still work through it, and may draw nothing meanwhile (2000 arrow keys to
  a page that takes 1.5 ms for each: not a frame for 2.6 s). Typed text is checked in the field through the
  accessibility tree, a selection it replaces included. Other keys into a browser are taken as done 5 ms each after
  the one before (an assumption: a page may take longer): the picture waits for that, but at most 2 s, and then comes
  when the screen is still with `settled: false` and `settle_reason: "renderer_unconfirmed"` (usually right, but not
  certain); not again where `wait_for_idle` or a picture already waited those 2 s for the same keys. So 400 arrow keys wait about 2 s for a settled picture, 5000 about 2 s for an unconfirmed one, and a few
  nothing beyond the usual. `settled` is never `true` without that, unless you waited for the result: a
  `wait_for_value` with `equals` or `length` in the window that got the keys, or a `wait_for_state` or
  `wait_for_element` (also `absent`), that was not so at its first look counts as the browser having taken them, so wait
  for what your last key does (the counter at 2000, not one that contains `K`). What held already when the wait began (a
  field the keys did not change, a counter whose length is 5 at 13000 and at 18000) confirms nothing. Where you know
  that what you wait for is the final result although it may hold at once (the browser was fast), say so with
  `"confirm_renderer": true` on the wait: then it confirms whenever it holds. For deterministic waits on DOM or app
  state (page loads, counters, heavy browser updates, the result of many keys), put `wait_for_element`,
  `wait_for_value`, `wait_for_state`, `wait_for_window` or `wait_for_change` in the batch. Screenshots default to 1280x800; pass `scale` (`--scale`, 0.25–1.0) for a smaller
  preview — action coordinates always stay in 1280x800 pixels.
- `ri3-agent --help` lists all actions, `ri3-agent mcp` is the same as an MCP server.
- Accessibility tree (AT-SPI): `elements` inspects the focused (or `--window ID`) window in your session—GTK, Chromium,
  Qt, Firefox—and returns short stable IDs, roles, names, descriptions, text/values, states and bounding rects in
  screenshot pixels, also of a web page in a session drawn at a scale (filter with `--role`, `--name`, `--interactive`,
  `--tree`, `--max-elements`, `--max-depth`; `--document` lists only the web page, without the browser's tabs, toolbar
  and menus, and keeps every other tool that takes an element to the page as well: `click_element`, `set_text`, the
  waits, `if` in a batch). What is on the screen is read first: a heading you see at the end of a long article is found by
  `elements`, `click_element`, `wait_for_element` and the others also where the page is too large to be read in full
  (`truncated: true`), and a flat list that is cut short has what is on the screen first, then the rest, each in the
  page's order; with several matches, actions take one on the screen first (also where the page's content overflows a
  box that is off the screen, as on Wikipedia). Give a `role` where you know it: in a browser that finds an element in
  a few tens of milliseconds also at the end of a long article, where a name alone may take some hundreds, and
  `elements` with a role lists all of them there (up to 500 of the role), not only those a walk of the page reaches. `click_element`, `focus_element` and `set_text` act by `id` or by `role`/`name` (using AT-SPI actions
  where available and falling back to coordinate clicks) and also work inside `batch`. `focus_element`, and `set_text`
  where it has to type, go on only once the accessibility tree shows the focus on that element: a disabled one is
  refused with `disabled` (also by `click_element` and `select_option`), one that takes no focus with `not_focusable`,
  and one whose focus does not show within a second with `focus_unconfirmed`. No key is sent then, so a `type` after
  `focus_element` in a batch never goes into another field. `set_text` then checks that the field shows exactly the
  text (a few milliseconds) and fails with `text_unconfirmed` where it does not, saying what the field shows: past
  `maxlength`, a field of digits only that dropped a comma or a sign, a page that stops the keys (`!?!` left it empty);
  Return right after it is refused then as well. Its reply says how it was checked: `"verified": "exact"`,
  `"formatted"` (with `"verify": "formatted"`, for a field that formats what it takes, as for Return above),
  `"unreadable"` (the field's text cannot be read: not checked) or `"skipped"` (`"verify": false`, for a field that
  shows what it takes differently, like a date picker). `select_option` chooses an
  option of a dropdown (`<select>`, a GTK combo box) or list by `option` (its name) or `option_index`, without opening
  it, and checks that the list shows it; a disabled option (`<option disabled>`) is refused at once with `disabled`,
  and nothing changes. `scroll_into_view` scrolls until an element is on the screen and gives its
  rect. `wait_for_element` waits until a matching element exists, or with `absent` until none is left (the whole tree
  searched, the element gone, or its window closed); where it timed out without having searched the whole tree it says
  `"tree_incomplete": true`; `wait_for_value` waits until an element's text or value matches
  `equals`, `not_equals`, `contains`, `length`, `min_length` or `non_empty` (the value of a dropdown is the option
  chosen; a control is preferred to its label); `wait_for_state` waits until an element is `checked`, `selected`,
  `enabled`, `focused`, `expanded`, `pressed`, `editable`, `busy`, `indeterminate`, `invalid` or `visible`, or with
  `"value": false` is not (the waits refuse secret-protected windows, and `wait_for_value` password fields, with
  `secret_protected`). Your session has its own private D-Bus and AT-SPI bus, so you only see windows of your own
  session.
- `user_in_control`: the user clicked or typed in your session and is working in it, for example to log in for you.
  Nothing was done. `ri3-agent wait_for_control [SECONDS]` waits until they leave its window, or until two minutes
  without input; take a new screenshot then, as they changed things. Screenshots work meanwhile. `session_status` and
  `windows` say who is in control.
- Secrets: `type --command TARGET PROGRAM ARGS…` (`from_command` in MCP) types what the program prints, without its last
  line end, into the focused field. You never see it, not even in errors. The program runs with your environment, so
  `op` can ask the user for approval in 1Password first. TARGET says where it may go, and is required:
  - A web page: `--expect-domain DOMAIN` (or `--expect-url URL`, whose host, and port and path if given, have to match),
    usually with `--expect-password`. The field and every frame it is in, up to the tab, have to be `https://` pages of
    exactly that host; Unicode and punycode names are the same (`münchen.de`, `xn--mnchen-3ya.de`). Subdomains only
    with `--include-subdomains`, which is refused for public suffixes (`com`, `co.uk`, `github.io`: the list is the one
    built into this version of `ri3-agent`), IP addresses and `localhost`. `http://` only for `localhost`, `127.0.0.1`
    and `[::1]`, through `--expect-url http://localhost…` or `--expect-domain localhost --allow-http-localhost`.
  - An app that is no browser (`sudo` in a terminal, `pinentry`): `--expect-app-id ID` and/or `--expect-title TITLE`
    (`expect_window: {"app_id": …, "title": …}` in MCP), exactly as `windows` shows them; prefer the app id, as a title
    can come from what runs in the window. Refused for browsers and for apps that show a web page, and for an app whose
    accessibility tree is too large to search in full (`a11y_unavailable`).
  - Not into X11 windows (`x11_unsupported`; `windows` says `"x11": true`): Xwayland keeps their titles for every X11
    tool (`wmctrl -l`), where a program could put what was typed and ri3 cannot hide it. Run the app on Wayland.
  - The page is checked through the browser's accessibility tree before the program runs (so `op` does not even ask for
    a wrong page), again before the first character, and after every character: the same field still has the focus, in
    the same window, in pages of that domain, and has one character more. Characters go one at a time, each only into
    the window, surface and text field the check before it saw. Anything unclear refuses: the address bar, a frame of
    another site, a page that navigated while `op` waited, two windows of the browser with the same title
    (`ambiguous_window`). Characters already typed cannot be taken back: if the page moves the focus while you type, it
    gets at most the character on its way (the accessibility tree learns of a move only after the page made it), and
    `type` stops with `domain_changed` and `typed`, so a `batch` stops before pressing Return or clicking Submit:

        echo '{"actions": [
          {"action": "set_text", "name": "Username", "text": "alice"},
          {"action": "focus_element", "role": "password text"},
          {"action": "type", "from_command": ["op", "read", "op://Private/Example/password"],
           "expect_domain": "example.com", "expect_password": true},
          {"action": "click_element", "role": "button", "name": "Sign in"}
        ], "screenshot": true}' | ri3-agent batch

  - Afterwards the page may show the secret (a "show password" button, a page that repeats what was typed, in its text
    or its title). So while the window it went into shows that page, `screenshot` and `zoom` come as always but cover
    that window with grey stripes and list it in `redacted` (also a `batch`'s picture), `elements` gives none of that
    window's text (`secret_protected`), and its title is hidden: `windows` and `session_status` say `"title": null,
    "secret_protected": true`, and the session's own `ri3-msg -t get_tree`, its events and window lists show a
    placeholder, as do errors that name the window (`window_gone`). Pictures programs inside the session take (`grim`) are covered the same way. All of that holds for
    every other window of that browser too, and a window it opens afterwards stays covered until it closes.
    `wait_for_window`, `expect_focus` and a batch's `"if": {"window": …}` match such a window by its title only once
    its page is gone, by the title `windows` shows then, so a `wait_for_window` for the page after the login (`"title":
    "Dashboard - Chromium"`) finds it without a screenshot before. A title that may still show the secret never
    matches, also not a pattern; by `app_id` or `window_id` the window is found as always, with `"title": null`.
  - That ends by itself once the browser shows another page: a new document that finished loading, with that field and
    its page gone (a single-page app that only changes its address or content does not count). The next screenshot
    shows the window then, without waiting; if the browser does not answer within a few hundredths of a second, that
    picture covers it and a later one shows it. Closing the window does not end it: the page can go on in another
    window of the browser (a tab dragged out), so its windows stay covered until the browser shows another page or ends.
    After a secret typed into an app that is no browser (`expect_window`) its window is covered until it closes. Else
    `ri3-agent unlock_screenshots` ends it, which you do only when you know the secret is not shown, e.g. in a terminal
    that does not echo it. Going back to the page covers it again, and as long as the browser runs and may still bring it back,
    in any of its windows, pictures that programs inside the session take (`grim`) keep its windows covered and
    `ri3-msg -t get_tree` keeps their titles hidden; `ri3-agent` looks first, and its screenshots, `windows` and
    `session_status` show them. `unlock_screenshots` ends that too.
    Only what a picture shows is covered: another window in front of a covered one's tab stays as it is.
  - That protects against a secret coming back to you by accident, and against pages; not against programs you run in
    the session, which can lift it like `unlock_screenshots` (and could run `op read` themselves).
  - Not caught: a page that sends what was typed on to the next page or to another site; a page that moves the focus
    while a character is on its way gets that one character; and the user's own screen (a screenshot of it shows the
    session's window as it is).
  - `--command` gives the program the time of `--timeout` (120 s) for all of it, its output included; what it leaves
    running goes with it.
  - Never pass secrets to `set_text` (it refuses password fields) or pipe them into `type --stdin`: those type anywhere.
- File choosers and dialogs open inside the session; type a path into them.
- Your files, `op`, ssh and gpg work in the session as outside. The keyring, `systemctl --user` and notifications do not.
- Everything you start with `launch` ends with the session.
- Text with emoji and other characters beyond U+FFFF goes into the text field that has the text cursor. Right after a
  click `type` waits until the app put the cursor there; if no text field gets it within a second, nothing of that
  text is typed (`no_text_field`) rather than something wrong.
- X11 apps (`windows` says `"x11": true`) get characters the keyboard layout lacks (`ż`, `ó`, Cyrillic) through a keymap
  of their own, which stays until the app confirmed it took the keys: they arrive as in a Wayland app, a few
  milliseconds later. An X11 window that cannot confirm that (it does not answer `_NET_WM_PING`, like `xterm`) refuses
  such text with `x11_unsupported` and nothing of it is typed; type there only characters of the layout, use
  `set_text`, or run the app on Wayland. If the app does not confirm within 10 s, `type` fails with `not_responding`.
- Failures say `"success": false` with an `error` for you to read and a `code`: `user_in_control`; `no_session` (start
  it); `out_of_screen` (a coordinate beside the screenshot); `invalid_params`; `not_found`; `unknown_action`;
  `command_failed` (`launch` or `--command`); `focus_changed` (`expect_focus` failed, or a secret was not typed, or only
  `typed` characters); `window_gone` (the window went away before it took your input: take a screenshot);
  `not_responding` (the app did not take its input for 10 s; nothing more was sent); `no_text_field`;
  `a11y_unavailable` (no accessibility tree to look at); `domain_mismatch` (the field is not in a page of the expected
  domain; nothing was typed); `domain_changed` (the page or field changed while typing; the rest of the batch was not
  run); `ambiguous_window`; `x11_unsupported` (no secret into an X11 window, or characters the layout lacks into one
  that cannot confirm keys; nothing was typed); `not_editable`; `not_password_field`; `not_focused`; `disabled` (an
  element or an option that is disabled; nothing was done); `not_focusable` and `focus_unconfirmed` (the element did not
  take the focus; no key was sent); `text_unconfirmed` (the field does not show what was typed or set: `set_text`, or
  Return after them, which was not pressed); `secret_protected`
  (`elements`, `wait_for_element`, or `wait_for_value` on a secret-protected window or password field); `timeout`; `session_stopping`; `no_ri3`; `failed` for
  anything else.

## Which tools work

| to | use | does not work here |
| --- | --- | --- |
| list windows, workspaces, monitors | `ri3-msg -t get_tree`, `get_workspaces`, `get_outputs` (JSON); i3ipc libraries | `wmctrl`, `xdotool search`, `xprop`, `xwininfo`, `xrandr`: they only see X11 apps |
| screenshot of the user's screen | `grim FILE.png`, `grim -o DP-1 FILE.png`, `grim -g "X,Y WxH" FILE.png`, region picked by the user: `slurp`; one window, also a hidden one: `grim -T ID FILE.png` (its identifier from `lswt`) | `maim`, `scrot`, `import`: black pictures |
| clipboard | `wl-copy`, `wl-paste` (`-l` lists the types); `xclip` and `xsel` work too | |
| type or press keys in the user's windows | `wtype TEXT`, `wtype -M ctrl v -m ctrl` | `xdotool`: X11 apps only |
| insert text from a program of your own (dictation, an emoji picker) | see [below](#programs-that-insert-text) | `XTEST`, XIM |
| input method for Chinese, Japanese, Korean … | `fcitx5`, without `GTK_IM_MODULE` and `QT_IM_MODULE` | |
| monitors: mode, scale, position | `output` lines in the config; `wlr-randr` for a try | `xrandr`, `autorandr` |
| monitors on/off | `ri3-msg 'output * power off'` (`on`) | `xset dpms` |
| keyboard layout, mouse, touchpad | `input` lines in the config | `setxkbmap`, `xmodmap`, `xinput`, `xset r` |
| lock | `swaylock -f`, `loginctl lock-session` if swayidle runs (`i3lock` starts swaylock here) | `xss-lock`, `xautolock` |
| idle time, video keeps the screen on | `swayidle`; apps inhibit it themselves | `xset s`, `xprintidle` |
| wallpaper | `swaybg` | `feh --bg-fill`, `nitrogen`, `xsetroot` |
| keys an app gets in every window | `bindsym KEY global APP_ID SHORTCUT_ID` in the config, or the app asks the user; `ri3-msg -t shortcuts` lists and changes them | grabbing keys: X11 apps only get those typed into X11 apps |
| menus | `rofi` (2.0 or later), `fuzzel` | `dmenu` runs on X11 |
| record or share the screen | the desktop portal (Chromium, Firefox, OBS), `wf-recorder` | `ffmpeg -f x11grab`, `simplescreenrecorder` |
| tray icons | StatusNotifierItem (`blueman-applet`) | X11 tray icons |
| volume, Wi-Fi, Bluetooth | `wpctl`, `nmcli`, `bluetoothctl`; the user has a panel for it on the bar (`ri3-msg bar controls toggle`) | `alsamixer` on the PipeWire device |
| night light, no idle timeout | `ri3-msg night_light toggle`, `ri3-msg stay_awake toggle`; `ri3-msg -t desktop` shows both | `redshift` |

X11 apps run through Xwayland (`DISPLAY` is set), so X11 tools start and may even succeed without any effect on the
screen. Do not conclude from them that a window or monitor is missing.

Windows with their place, for `focus`, `grim -g` and so on (coordinates are the same everywhere; on a monitor with scale
1.5 they are 1/1.5 of its pixels):

    ri3-msg -t get_tree | jq -r '.. | objects | select(.app_id? or .window?) |
        "\(.id)\t\(.app_id // .window_properties.class)\t\(.rect.x),\(.rect.y) \(.rect.width)x\(.rect.height)\t\(.name)"'

`window` is a number for X11 windows and null for Wayland ones, which have an `app_id` instead.

## Programs that insert text

Two Wayland protocols do that. `wtype` speaks the second one; a program you write should try the first one before:

- `zwp_input_method_v2`: commits whole strings in any script into the focused text field (foot, GTK, Chromium …), can
  show text that is not final yet, and learns what is around the cursor. Connect, wait up to half a second for
  `activate` and `done`, send `commit_string` (at most 4000 bytes) and `commit` with the number of `done` events so far,
  disconnect. `unavailable` means another input method is running (fcitx5). No `activate` means there is no text field.
- `zwp_virtual_keyboard_v1`: presses keys, with a keymap of its own for characters the user's layout lacks. Works in
  every window and also for Enter and key combinations, but ri3's key bindings see those keys.

Neither exists in an agent session; use `ri3-agent type` there.

## Commands

`ri3-msg COMMAND` runs any i3 command and prints `[{"success":true}]` or the error (`i3-msg` is the same program here):

    ri3-msg '[con_id=94]' focus
    ri3-msg '[class="thunderbird"] move container to workspace 4'     # `class` is also the app_id; title, workspace, con_mark …
    ri3-msg 'exec --no-startup-id foot'     # started by ri3, so it outlives your shell; opens on the user's workspace

`ri3-msg -t subscribe -m '["window","workspace"]'` follows events. `restart` is safe: ri3 starts anew (also into a new
version) and all apps stay open. `exit` ends the session and with it every app, probably including you. Never kill
`ri3`, `ri3-session` or `Xwayland`.

## Configuration

ri3 reads the first of `~/.config/ri3/config`, `~/.config/i3/config` (and i3's other places); `ri3-msg -t get_version`
names the file in `loaded_config_file_name`. Usually the ri3 one has `include ~/.config/i3/config` and the differences
below, so i3 and ri3 share everything else: change bindings, colors and the bar in the i3 file, and monitors, input
devices, idle and locking in the ri3 one.

    ri3 -C                 # check it: errors, and lines that use X11-only programs with what to use instead
    ri3-msg reload         # apply it; `exec` lines only run at login, `exec_always` ones now too

Beyond i3's syntax:

    output DP-1 mode 2560x1440@144Hz position 0 0
    output DP-3 mode 3840x2160@60Hz scale 1.5 position 2560 0
    input type:keyboard {
        xkb_layout pl
        xkb_numlock enabled
        repeat_delay 250
        repeat_rate 40
    }
    input type:touchpad tap enabled
    primary_selection disabled          # no middle click paste
    bindsym Scroll_Lock global org.example.App push-to-talk     # an app's own shortcut, held as long as the key
    sandbox_allow org.example.Panel layer_shell                  # a Flatpak app may have panels, which sandboxed ones may not

- Monitors go by the kernel's names (`DP-1`, see `ri3-msg -t get_outputs`); names from `xrandr` on amdgpu and others
  (`DisplayPort-0`) are understood too. `scale` makes things larger. Do not set `Xft.dpi` as well.
- A binding in a file replaces the same key's binding in the files it includes. `exec` lines add up; those that only start
  X11 tools like `xrandr`, `xset` or `xss-lock` are skipped.
- `bindsym --inhibited …` also works while a remote desktop or virtual machine has all keys, and `shortcuts_inhibitor
  disable` (with criteria, or in `for_window`) keeps a window from getting them. Super+Escape takes them back.
- `,` and `;` end an i3 command, also inside `exec`, unless the whole command is in double quotes.

## When something is wrong

- ri3 logs to its standard error: under LightDM that is `~/.xsession-errors`, under SDDM
  `~/.local/share/sddm/wayland-session.log`, under GDM `journalctl --user -b`.
- An error in the config shows as a red bar at the top, and in `ri3 -C`.
- An app is blurry: it runs on X11 (it has a `window` number). Chromium, Electron, GTK and Qt apps run on Wayland by
  themselves; check for an `--ozone-platform=x11`, `GDK_BACKEND=x11` or `QT_QPA_PLATFORM=xcb`.
- A service cannot open windows or the portal does not answer: `systemctl --user show-environment` has to have this
  session's `WAYLAND_DISPLAY`; `systemctl --user restart` what started before ri3.
- Everything is black or shows the lock screen in screenshots: the session is locked. Only the user can unlock it.
