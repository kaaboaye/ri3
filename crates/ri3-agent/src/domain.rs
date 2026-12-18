//! Where a secret may be typed (`type` with `from_command`): every call names its target.
//!
//! - In a browser `expect_domain` or `expect_url`: the focused field and every document it is in (frames up to the tab)
//!   have to be `https://` pages of exactly that host. Subdomains only with `include_subdomains`, and never below a
//!   public suffix (`com`, `co.uk`, `github.io`) by Mozilla's Public Suffix List as built into the `psl` crate: the list
//!   is as new as that dependency, so `cargo update -p psl` brings in suffixes added since. Hosts on both sides are
//!   compared in IDNA's ASCII form (UTS #46, `idna` crate), so `münchen.de` and `xn--mnchen-3ya.de` are the same and a
//!   look-alike in another script is not.
//! - Outside a browser (`sudo` in a terminal, `pinentry`): `expect_window` with the window's exact `app_id` and/or
//!   `title`. Refused for browsers, which need a domain.
//!
//! Failures have fixed messages: never an address, title or text of the page, which may quote what was typed.

use serde_json::Value;

use crate::a11y::FocusedDocument;
use crate::session::Failure;

/// What must hold for the focused target before (and during/after) typing a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetPolicy {
    pub kind: TargetKind,
    pub expect_password: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetKind {
    Browser(DomainRule),
    Window(WindowRule),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainRule {
    /// IDNA-normalized lowercase ASCII host without trailing dot (e.g. `"github.com"`, `"xn--mnchen-3ya.de"`).
    pub host: String,
    /// Whether subdomains (`*.host`) are allowed. False by default; only true with explicit `include_subdomains`
    /// on a registrable (non-public-suffix, non-IP, non-localhost) domain.
    pub allow_subdomains: bool,
    /// Whether `http://` is explicitly permitted (only ever true for loopback hosts).
    pub allow_http: bool,
    /// Required effective port if explicitly constrained (from `expect_url`).
    pub port: Option<u16>,
    /// Required path prefix if explicitly constrained (from `expect_url`, e.g. `"/login"`).
    pub path_prefix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl TargetPolicy {
    /// Returns true if any secret-target parameter is present on `params` (used to reject them on plain `type`).
    pub fn has_policy_params(params: &Value) -> bool {
        params.get("expect_domain").is_some()
            || params.get("domain").is_some()
            || params.get("expect_url").is_some()
            || params.get("expect_window").is_some()
            || params.get("include_subdomains").is_some()
            || params.get("allow_http_localhost").is_some()
            || params.get("expect_password").is_some()
    }

    /// Parses and validates the mandatory target policy for `from_command`.
    /// Refuses with `invalid_params` when no target (`expect_domain`, `expect_url`, or `expect_window`) is given.
    pub fn from_params_required(params: &Value) -> Result<TargetPolicy, Failure> {
        let expect_domain = params.get("expect_domain").or_else(|| params.get("domain"));
        let expect_url = params.get("expect_url");
        let expect_window = params.get("expect_window");
        let include_subdomains = params["include_subdomains"] == true;
        let allow_http_localhost = params["allow_http_localhost"] == true;
        let expect_password = params["expect_password"] == true;

        let count = usize::from(expect_domain.is_some()) + usize::from(expect_url.is_some()) + usize::from(expect_window.is_some());
        if count == 0 {
            return Err(Failure::new(
                "invalid_params",
                "from_command requires an explicit target: pass expect_domain or expect_url for browsers, or expect_window for non-browser apps",
            ));
        }
        if count > 1 {
            return Err(Failure::new(
                "invalid_params",
                "pass exactly one of expect_domain, expect_url, or expect_window",
            ));
        }

        let kind = if let Some(val) = expect_domain {
            let raw = val.as_str().ok_or_else(|| Failure::from("expect_domain must be a string"))?;
            TargetKind::Browser(parse_domain_rule(raw, include_subdomains, allow_http_localhost)?)
        } else if let Some(val) = expect_url {
            if allow_http_localhost {
                return Err(Failure::from(
                    "allow_http_localhost is only used with expect_domain; use http://localhost in expect_url",
                ));
            }
            let raw = val.as_str().ok_or_else(|| Failure::from("expect_url must be a string"))?;
            TargetKind::Browser(parse_url_rule(raw, include_subdomains)?)
        } else if let Some(val) = expect_window {
            if include_subdomains || allow_http_localhost {
                return Err(Failure::from("include_subdomains and allow_http_localhost cannot be used with expect_window"));
            }
            TargetKind::Window(parse_window_rule(val)?)
        } else {
            unreachable!()
        };

        Ok(TargetPolicy { kind, expect_password })
    }

    /// Validates a [`FocusedDocument`] snapshot against a browser policy.
    /// Returns ONLY fixed error codes and fixed static messages (never echoing page-controlled text).
    pub fn verify_browser(&self, doc: &FocusedDocument) -> Result<(), Failure> {
        let TargetKind::Browser(rule) = &self.kind else {
            return Err(Failure::new("invalid_params", "expected browser domain policy"));
        };
        if doc.document_urls.is_empty() {
            return Err(Failure::new(
                "domain_mismatch",
                "focused element is not inside a browser web document with a verifiable URL",
            ));
        }
        // Verify EVERY containing document URL (both innermost iframe and top-level tab document).
        for url in &doc.document_urls {
            rule.verify_url(url)?;
        }
        if !doc.editable {
            return Err(Failure::new("not_editable", "focused element is not an editable field"));
        }
        if self.expect_password && !doc.password {
            return Err(Failure::new("not_password_field", "focused element is not a password field"));
        }
        Ok(())
    }
}

impl WindowRule {
    /// Verifies exact `app_id` and/or `title` on a non-browser window.
    /// Returns ONLY fixed static error messages (never echoing live window titles or app IDs).
    pub fn verify_window(&self, app_id: Option<&str>, title: Option<&str>) -> Result<(), Failure> {
        if is_browser_app_id(app_id) {
            return Err(Failure::new(
                "invalid_params",
                "expect_window cannot be used with a browser window; use expect_domain or expect_url",
            ));
        }
        if let Some(expected_app) = &self.app_id
            && app_id != Some(expected_app.as_str())
        {
            return Err(Failure::new("focus_changed", "focused window does not match expected app_id"));
        }
        if let Some(expected_title) = &self.title
            && title != Some(expected_title.as_str())
        {
            return Err(Failure::new("focus_changed", "focused window does not match expected title"));
        }
        Ok(())
    }
}

/// Whether `app_id` is that of a web browser, where `expect_window` is refused (pages need `expect_domain`). Goes by the
/// words of the id, so `org.chromium.Chromium`, `google-chrome` and `brave-browser` are browsers and `operator` is not.
/// An app with a web page this does not know is still caught by its accessibility tree (see `a11y`).
pub fn is_browser_app_id(app_id: Option<&str>) -> bool {
    const BROWSERS: &[&str] = &[
        "browser", "chromium", "chrome", "firefox", "librewolf", "waterfox", "zen", "brave", "vivaldi", "opera", "msedge",
        "edge", "epiphany", "falkon", "qutebrowser", "midori", "torbrowser", "mullvadbrowser", "floorp", "thorium",
        "konqueror", "webkit", "seamonkey", "palemoon", "icecat",
    ];
    let Some(raw) = app_id else { return false };
    raw.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|word| BROWSERS.contains(&word))
}

fn parse_window_rule(val: &Value) -> Result<WindowRule, Failure> {
    let Some(obj) = val.as_object() else {
        return Err(Failure::from("expect_window must be an object with app_id and/or title"));
    };
    let app_id = match obj.get("app_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => return Err(Failure::from("expect_window.app_id must be a non-empty string")),
    };
    let title = match obj.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => return Err(Failure::from("expect_window.title must be a non-empty string")),
    };
    if app_id.is_none() && title.is_none() {
        return Err(Failure::from("expect_window requires at least one of app_id or title"));
    }
    if let Some(app) = app_id.as_deref()
        && is_browser_app_id(Some(app))
    {
        return Err(Failure::new(
            "invalid_params",
            "expect_window cannot be used with a browser window; use expect_domain or expect_url",
        ));
    }
    Ok(WindowRule { app_id, title })
}

impl DomainRule {
    /// Verifies `raw_url` against this rule.
    /// Returns ONLY fixed static error messages (never echoing the live URL, host, port, or path).
    pub fn verify_url(&self, raw_url: &str) -> Result<(), Failure> {
        let parsed = parse_http_url(raw_url)
            .map_err(|_| Failure::new("domain_mismatch", "document URL is invalid or unsupported"))?;
        match parsed.scheme.as_str() {
            "https" => {}
            "http" if self.allow_http && is_loopback(&parsed.host) => {}
            "http" => {
                return Err(Failure::new(
                    "domain_mismatch",
                    "document URL uses insecure http:// (https is required unless http://localhost is explicitly allowed)",
                ));
            }
            _ => {
                return Err(Failure::new("domain_mismatch", "document URL uses an unsupported scheme"));
            }
        }
        let host_ok = if self.allow_subdomains {
            parsed.host == self.host || parsed.host.ends_with(&format!(".{}", self.host))
        } else {
            parsed.host == self.host
        };
        if !host_ok {
            let msg = if !self.allow_subdomains && parsed.host.ends_with(&format!(".{}", self.host)) {
                "document host is a subdomain of the expected domain; pass include_subdomains: true if intended"
            } else {
                "document host does not match expected domain"
            };
            return Err(Failure::new("domain_mismatch", msg));
        }
        if let Some(expected_port) = self.port
            && parsed.port != expected_port
        {
            return Err(Failure::new("domain_mismatch", "document port does not match expected port"));
        }
        if let Some(prefix) = &self.path_prefix
            && !path_matches(&parsed.path, prefix)
        {
            return Err(Failure::new("domain_mismatch", "document path does not match expected path prefix"));
        }
        Ok(())
    }
}

/// Validates that `host` may safely allow subdomain matching: rejects IP literals, `localhost`, bare single-label
/// names, and any ICANN or private entry on Mozilla's Public Suffix List (e.g. `com`, `co.uk`, `github.io`).
fn validate_subdomain_base(host: &str) -> Result<(), Failure> {
    if is_ip_literal(host) || is_loopback(host) {
        return Err(Failure::new(
            "invalid_params",
            "include_subdomains cannot be used with loopback or IP literals",
        ));
    }
    if !host.contains('.') || psl::domain_str(host).is_none() || psl::suffix_str(host) == Some(host) {
        return Err(Failure::new(
            "invalid_params",
            "include_subdomains cannot be used on a public suffix; specify a registrable domain",
        ));
    }
    Ok(())
}

fn parse_domain_rule(raw: &str, include_subdomains: bool, allow_http_localhost: bool) -> Result<DomainRule, Failure> {
    let host = normalize_host(raw).map_err(|_| Failure::new("invalid_params", "invalid expect_domain"))?;
    if allow_http_localhost && !is_loopback(&host) {
        return Err(Failure::from("allow_http_localhost may only be used with localhost, 127.0.0.1, or ::1"));
    }
    if include_subdomains {
        validate_subdomain_base(&host)?;
    }
    Ok(DomainRule {
        allow_subdomains: include_subdomains,
        allow_http: allow_http_localhost && is_loopback(&host),
        host,
        port: None,
        path_prefix: None,
    })
}

fn parse_url_rule(raw: &str, include_subdomains: bool) -> Result<DomainRule, Failure> {
    let parsed = parse_http_url(raw).map_err(|_| Failure::new("invalid_params", "invalid expect_url"))?;
    let allow_http = match parsed.scheme.as_str() {
        "https" => false,
        "http" if is_loopback(&parsed.host) => true,
        "http" => {
            return Err(Failure::from(
                "expect_url requires https:// (http:// is only permitted for localhost / 127.0.0.1 / [::1])",
            ));
        }
        _ => return Err(Failure::from("expect_url must start with https:// (or http://localhost)")),
    };
    if include_subdomains {
        validate_subdomain_base(&parsed.host)?;
    }
    let explicit_port = has_explicit_port(raw);
    let path_prefix = if parsed.path.is_empty() || parsed.path == "/" { None } else { Some(parsed.path) };
    Ok(DomainRule {
        allow_subdomains: include_subdomains,
        allow_http,
        host: parsed.host,
        port: explicit_port.then_some(parsed.port),
        path_prefix,
    })
}

fn has_explicit_port(raw: &str) -> bool {
    let Some((_, rest)) = raw.split_once("://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if let Some(after_bracket) = authority.strip_prefix('[').and_then(|s| s.split_once(']')).map(|(_, r)| r) {
        after_bracket.starts_with(':')
    } else {
        authority.contains(':')
    }
}

/// Strictly parses an `http://` or `https://` URL, rejecting userinfo (`@`), backslashes, whitespace, and malformed
/// hostnames/ports. Hostnames are IDNA-normalized to lowercase ASCII punycode.
pub fn parse_http_url(raw: &str) -> Result<ParsedUrl, &'static str> {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL contains control characters or whitespace");
    }
    let Some((scheme_raw, rest)) = raw.split_once("://") else {
        return Err("missing scheme://");
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err("scheme must be https or http");
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let after_authority = &rest[authority_end..];
    if authority.is_empty() {
        return Err("empty host");
    }
    if authority.contains('@') {
        return Err("userinfo (@) is not permitted in URLs");
    }
    if authority.contains('\\') {
        return Err("backslash is not permitted in URL authority");
    }

    let (host_raw, port_raw) = if let Some(inner) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = inner.split_once(']') else {
            return Err("unclosed IPv6 bracket");
        };
        if tail.is_empty() {
            (ipv6, None)
        } else if let Some(port) = tail.strip_prefix(':') {
            (ipv6, Some(port))
        } else {
            return Err("unexpected characters after IPv6 literal");
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err("unbracketed colons in authority");
        }
        (h, Some(p))
    } else {
        (authority, None)
    };

    let host = normalize_host(host_raw)?;
    let default_port = if scheme == "https" { 443 } else { 80 };
    let port = match port_raw {
        None => default_port,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            let parsed = p.parse::<u16>().map_err(|_| "invalid port number")?;
            if parsed == 0 {
                return Err("port cannot be 0");
            }
            parsed
        }
        Some(_) => return Err("invalid port"),
    };

    let path_end = after_authority.find(['?', '#']).unwrap_or(after_authority.len());
    let path = &after_authority[..path_end];
    if path.contains('\\') {
        return Err("backslash is not permitted in URL path");
    }
    let path = if path.is_empty() { "/".to_string() } else { path.to_string() };

    Ok(ParsedUrl { scheme, host, port, path })
}

/// Normalizes a hostname via strict IDNA (UTS #46 / punycode) into lowercase ASCII without a trailing dot.
fn normalize_host(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() || raw.len() > 253 {
        return Err("empty or overlong host");
    }
    let trimmed = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(raw);
    if trimmed == "::1" {
        return Ok("::1".to_string());
    }
    let without_trailing_dot = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if without_trailing_dot.is_empty() || without_trailing_dot.starts_with('.') || without_trailing_dot.contains("..") {
        return Err("empty DNS label");
    }
    let ascii = idna::domain_to_ascii_strict(without_trailing_dot).map_err(|_| "invalid IDNA host")?;
    let host = ascii.strip_suffix('.').unwrap_or(&ascii);
    if host.is_empty() || host.len() > 253 || host.contains("..") || host.starts_with('.') {
        return Err("empty DNS label");
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("invalid characters in host");
        }
    }
    Ok(host.to_string())
}

fn is_loopback(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1" || host == "::1"
}

fn is_ip_literal(host: &str) -> bool {
    host.contains(':') || host.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn path_matches(actual: &str, expected_prefix: &str) -> bool {
    let prefix = expected_prefix.trim_end_matches('/');
    if prefix.is_empty() {
        return true;
    }
    actual == prefix || actual.starts_with(&format!("{prefix}/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_host_is_required_by_default() {
        let exact = parse_domain_rule("example.test", false, false).unwrap();
        assert!(exact.verify_url("https://example.test").is_ok());
        assert!(exact.verify_url("https://example.test/login?next=/").is_ok());
        assert!(exact.verify_url("https://EXAMPLE.TEST./login").is_ok());

        // Subdomains are rejected unless include_subdomains is explicitly set.
        assert_eq!(exact.verify_url("https://auth.example.test:8443/signin").unwrap_err().code, "domain_mismatch");

        // Spoofed lookalikes, wrong scheme, userinfo, backslashes are always rejected.
        assert!(exact.verify_url("http://example.test/login").is_err());
        assert!(exact.verify_url("https://evilexample.test/login").is_err());
        assert!(exact.verify_url("https://example.test.evil.com/login").is_err());
        assert!(exact.verify_url("https://example.test@evil.com/login").is_err());
        assert!(exact.verify_url("https://example.test\\@evil.com/login").is_err());
        assert!(exact.verify_url("file:///example.test/login").is_err());
        assert!(exact.verify_url("javascript:alert(1)").is_err());
        assert!(exact.verify_url("about:blank").is_err());
    }

    #[test]
    fn explicit_subdomains_and_public_suffix_rejection() {
        let with_subs = parse_domain_rule("example.test", true, false).unwrap();
        assert!(with_subs.verify_url("https://example.test/login").is_ok());
        assert!(with_subs.verify_url("https://auth.example.test:8443/signin").is_ok());
        assert!(with_subs.verify_url("https://a.b.example.test/").is_ok());
        assert!(with_subs.verify_url("https://evilexample.test/").is_err());
        assert!(with_subs.verify_url("https://example.test.evil.com/").is_err());

        // Public suffixes (ICANN and private PSL entries, including IDN public suffixes) MUST be rejected.
        for suffix in [
            "com",
            "org",
            "co.uk",
            "github.io",
            "s3.amazonaws.com",
            "blogspot.com",
            "test",
            "рф",
            "xn--p1ai",
            "localhost",
            "127.0.0.1",
            "::1",
        ] {
            let err = parse_domain_rule(suffix, true, false).unwrap_err();
            assert_eq!(err.code, "invalid_params", "expected public suffix {suffix:?} to be rejected");
        }

        // Registrable domains under public suffixes are accepted for include_subdomains.
        for registrable in ["example.com", "myorg.github.io", "example.co.uk", "example.test", "münchen.de"] {
            assert!(parse_domain_rule(registrable, true, false).is_ok(), "expected {registrable:?} to be accepted");
        }
    }

    #[test]
    fn idna_punycode_normalization_works_on_both_sides() {
        let uni = parse_domain_rule("münchen.de", false, false).unwrap();
        assert_eq!(uni.host, "xn--mnchen-3ya.de");
        assert!(uni.verify_url("https://xn--mnchen-3ya.de/login").is_ok());
        assert!(uni.verify_url("https://münchen.de/login").is_ok());
        assert!(uni.verify_url("https://MÜNCHEN.DE./login").is_ok());
        assert!(uni.verify_url("https://sub.münchen.de/login").is_err());

        let puny = parse_domain_rule("xn--mnchen-3ya.de", true, false).unwrap();
        assert!(puny.verify_url("https://münchen.de/login").is_ok());
        assert!(puny.verify_url("https://bücher.münchen.de/login").is_ok());
        assert!(puny.verify_url("https://xn--bcher-kva.xn--mnchen-3ya.de/login").is_ok());

        let url_rule = parse_url_rule("https://münchen.de/login", false).unwrap();
        assert!(url_rule.verify_url("https://xn--mnchen-3ya.de/login").is_ok());
    }

    #[test]
    fn from_command_requires_explicit_target_and_blocks_browsers_for_expect_window() {
        // Missing target -> invalid_params.
        assert_eq!(TargetPolicy::from_params_required(&json!({})).unwrap_err().code, "invalid_params");
        assert_eq!(
            TargetPolicy::from_params_required(&json!({ "expect_password": true })).unwrap_err().code,
            "invalid_params"
        );
        // Combining two target types -> invalid_params.
        assert_eq!(
            TargetPolicy::from_params_required(&json!({
                "expect_domain": "example.test",
                "expect_window": { "app_id": "foot" },
            }))
            .unwrap_err()
            .code,
            "invalid_params"
        );
        // Browser app_id in expect_window -> invalid_params.
        assert_eq!(
            TargetPolicy::from_params_required(&json!({ "expect_window": { "app_id": "chromium" } })).unwrap_err().code,
            "invalid_params"
        );
        assert_eq!(
            TargetPolicy::from_params_required(&json!({ "expect_window": { "app_id": "Firefox" } })).unwrap_err().code,
            "invalid_params"
        );
        for browser in ["org.chromium.Chromium", "google-chrome", "brave-browser", "org.mozilla.firefox", "tor-browser"] {
            assert!(is_browser_app_id(Some(browser)), "{browser}");
        }
        for app in ["foot", "operator", "org.gnome.Terminal", "pinentry-qt", "kitty", "citizen"] {
            assert!(!is_browser_app_id(Some(app)), "{app}");
        }
        // Valid non-browser expect_window.
        let policy = TargetPolicy::from_params_required(&json!({
            "expect_window": { "app_id": "foot", "title": "secret" },
        }))
        .unwrap();
        let TargetKind::Window(rule) = &policy.kind else { panic!("expected window rule") };
        assert!(rule.verify_window(Some("foot"), Some("secret")).is_ok());
        assert_eq!(rule.verify_window(Some("foot"), Some("secret2")).unwrap_err().code, "focus_changed");
        assert_eq!(rule.verify_window(Some("alacritty"), Some("secret")).unwrap_err().code, "focus_changed");
        assert_eq!(rule.verify_window(Some("chromium"), Some("secret")).unwrap_err().code, "invalid_params");
    }

    #[test]
    fn secret_verification_errors_never_echo_page_controlled_content() {
        let canary = "CANARY_PAGE_SECRET_98765";
        let policy = TargetPolicy::from_params_required(&json!({
            "expect_url": "https://bank.test:8443/login",
            "expect_password": true,
        }))
        .unwrap();

        let mk = |urls: Vec<String>, editable: bool, password: bool| FocusedDocument {
            element_id: "1.1/10".into(),
            top_document_id: Some("1.1/2".into()),
            top_document_holder: None,
            editable,
            password,
            document_urls: urls,
            focus_serial: Some(1),
        };

        let cases = [
            mk(vec![format!("https://bank.test:8443/{canary}")], true, true),
            mk(vec![format!("https://{canary}.evil.test/login")], true, true),
            mk(vec![format!("javascript:{canary}")], true, true),
            mk(vec!["https://bank.test:8443/login".into(), format!("https://{canary}.test/")], true, true),
            mk(vec!["https://bank.test:8443/login".into()], true, false),
            mk(vec!["https://bank.test:8443/login".into()], false, false),
        ];
        for doc in cases {
            let err = policy.verify_browser(&doc).unwrap_err();
            assert!(!err.message.contains(canary), "error message leaked page-controlled canary: {}", err.message);
        }

        let win_rule = WindowRule { app_id: Some("foot".into()), title: Some("sudo".into()) };
        let err = win_rule.verify_window(Some("foot"), Some(canary)).unwrap_err();
        assert!(!err.message.contains(canary), "window error leaked live title: {}", err.message);
    }

    #[test]
    fn http_only_permitted_when_explicitly_localhost() {
        let strict_local = parse_domain_rule("localhost", false, false).unwrap();
        assert!(strict_local.verify_url("http://localhost:8080/login").is_err());
        assert!(strict_local.verify_url("https://localhost:8080/login").is_ok());

        let allowed_local = parse_domain_rule("localhost", false, true).unwrap();
        assert!(allowed_local.verify_url("http://localhost:8080/login").is_ok());
        assert!(allowed_local.verify_url("https://localhost/login").is_ok());
        assert!(allowed_local.verify_url("http://evil.localhost/login").is_err());

        assert!(parse_domain_rule("example.test", false, true).is_err());
        assert!(parse_url_rule("http://example.test/login", false).is_err());

        let url_rule = parse_url_rule("http://localhost:8080/login", false).unwrap();
        assert!(url_rule.verify_url("http://localhost:8080/login").is_ok());
        assert!(url_rule.verify_url("http://localhost:8080/login/step2").is_ok());
        assert!(url_rule.verify_url("http://localhost:8080/login-evil").is_err());
        assert!(url_rule.verify_url("http://localhost:9090/login").is_err());
    }

    #[test]
    fn policy_verifies_all_ancestor_documents_and_field_type() {
        let policy = TargetPolicy::from_params_required(&json!({
            "expect_domain": "bank.test",
            "expect_password": true,
        }))
        .unwrap();

        let mk = |urls: Vec<&str>, editable: bool, password: bool| FocusedDocument {
            element_id: "1.1/10".into(),
            top_document_id: Some("1.1/2".into()),
            top_document_holder: None,
            editable,
            password,
            document_urls: urls.into_iter().map(String::from).collect(),
            focus_serial: Some(1),
        };

        assert!(policy.verify_browser(&mk(vec!["https://bank.test/login"], true, true)).is_ok());
        assert_eq!(policy.verify_browser(&mk(vec!["https://bank.test/login"], true, false)).unwrap_err().code, "not_password_field");
        assert_eq!(policy.verify_browser(&mk(vec!["https://bank.test/login"], false, true)).unwrap_err().code, "not_editable");
        assert_eq!(policy.verify_browser(&mk(vec![], true, true)).unwrap_err().code, "domain_mismatch");
        assert_eq!(
            policy.verify_browser(&mk(vec!["https://bank.test/frame", "https://evil.test/phish"], true, true)).unwrap_err().code,
            "domain_mismatch"
        );
        assert_eq!(
            policy.verify_browser(&mk(vec!["https://evil.test/frame", "https://bank.test/login"], true, true)).unwrap_err().code,
            "domain_mismatch"
        );
    }
}
