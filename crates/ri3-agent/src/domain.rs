//! Which windows are browsers.

/// Whether `app_id` is that of a web browser. Goes by the words of the id, so `org.chromium.Chromium`, `google-chrome` and `brave-browser` are browsers and `operator` is not.
pub fn is_browser_app_id(app_id: Option<&str>) -> bool {
    const BROWSERS: &[&str] = &[
        "browser", "chromium", "chrome", "firefox", "librewolf", "waterfox", "zen", "brave", "vivaldi", "opera", "msedge",
        "edge", "epiphany", "falkon", "qutebrowser", "midori", "torbrowser", "mullvadbrowser", "floorp", "thorium",
        "konqueror", "webkit", "seamonkey", "palemoon", "icecat",
    ];
    let Some(raw) = app_id else { return false };
    raw.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|word| BROWSERS.contains(&word))
}
