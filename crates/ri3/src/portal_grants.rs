//! HMAC-SHA256-signed restore tokens and persistent grant store for security-sensitive portals
//! (`RemoteDesktop` and `InputCapture`).
//!
//! A secret 256-bit key lives in `$XDG_STATE_HOME/ri3/portal-secret` (mode `0600`) and active remembered
//! grants live in `$XDG_STATE_HOME/ri3/portal-grants.json` (mode `0600`). Every `restore_data` blob returned
//! to `xdg-desktop-portal` is authenticated with HMAC-SHA256 over the grant id, portal kind, `app_id`,
//! granted device/capability mask, and optional ScreenCast target, and is accepted only while that grant
//! remains in `portal-grants.json`.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

const SECRET_FILE: &str = "portal-secret";
const GRANTS_FILE: &str = "portal-grants.json";
const VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantKind {
    RemoteDesktop,
    InputCapture,
}

impl GrantKind {
    fn tag(self) -> &'static str {
        match self {
            GrantKind::RemoteDesktop => "remote_desktop",
            GrantKind::InputCapture => "input_capture",
        }
    }
}

/// One remembered permission grant stored on disk until revoked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalGrant {
    pub id: String,
    pub kind: GrantKind,
    pub app_id: String,
    /// Granted device bitmask (RemoteDesktop) or capability bitmask (InputCapture).
    pub mask: u32,
    /// Optional ScreenCast target restore JSON (for combined RemoteDesktop + ScreenCast).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast: Option<String>,
}

impl PortalGrant {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "kind": self.kind,
            "app_id": self.app_id,
            "mask": self.mask,
            "has_cast": self.cast.is_some(),
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct SignedRestore {
    v: u32,
    id: String,
    kind: GrantKind,
    app_id: String,
    mask: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cast: Option<String>,
    mac: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GrantFile {
    #[serde(default)]
    grants: Vec<PortalGrant>,
}

pub struct PortalGrants {
    dir: PathBuf,
    secret: [u8; 32],
    grants: Vec<PortalGrant>,
}

impl Default for PortalGrants {
    fn default() -> PortalGrants {
        PortalGrants::load(crate::agent::state_dir())
    }
}

impl PortalGrants {
    pub fn load(dir: PathBuf) -> PortalGrants {
        let secret = load_or_create_secret(&dir);
        let grants = load_grants(&dir.join(GRANTS_FILE));
        PortalGrants { dir, secret, grants }
    }

    /// Creates and persists a new remembered grant, returning `(grant_id, signed_restore_data)`.
    pub fn issue(
        &mut self,
        kind: GrantKind,
        app_id: &str,
        mask: u32,
        cast: Option<String>,
    ) -> (String, String) {
        let id = hex_encode(&random_bytes::<16>());
        let grant = PortalGrant { id: id.clone(), kind, app_id: app_id.to_string(), mask, cast };
        let signed = self.sign(&grant);
        self.grants.push(grant);
        self.save();
        (id, signed)
    }

    /// Re-encodes an existing grant as signed `restore_data` (used when restoring without duplicating the entry).
    pub fn resign(&self, grant: &PortalGrant) -> String {
        self.sign(grant)
    }

    /// Verifies the HMAC-SHA256 signature, `kind`, `app_id`, requested `mask` subset, and active grant-store entry.
    pub fn verify(&self, kind: GrantKind, app_id: &str, requested_mask: u32, data: &str) -> Option<&PortalGrant> {
        let parsed: SignedRestore = serde_json::from_str(data).ok()?;
        if parsed.v != VERSION
            || parsed.kind != kind
            || parsed.app_id != app_id
            || (requested_mask & parsed.mask) != requested_mask
        {
            return None;
        }
        let mac_bytes = hex_decode_32(&parsed.mac)?;
        let mac = mac_for(&self.secret, parsed.kind, &parsed.id, &parsed.app_id, parsed.mask, parsed.cast.as_deref());
        mac.verify_slice(&mac_bytes).ok()?;
        self.grants.iter().find(|g| {
            g.id == parsed.id
                && g.kind == parsed.kind
                && g.app_id == parsed.app_id
                && g.mask == parsed.mask
                && g.cast == parsed.cast
        })
    }

    /// Revokes one grant by id. Returns whether a grant was removed.
    pub fn revoke_by_id(&mut self, id: &str) -> bool {
        let before = self.grants.len();
        self.grants.retain(|g| g.id != id);
        let removed = self.grants.len() != before;
        if removed {
            self.save();
        }
        removed
    }

    /// Revokes every grant of `kind` for `app_id`. Returns the number removed.
    pub fn revoke_by_app(&mut self, kind: GrantKind, app_id: &str) -> usize {
        let before = self.grants.len();
        self.grants.retain(|g| !(g.kind == kind && g.app_id == app_id));
        let removed = before - self.grants.len();
        if removed > 0 {
            self.save();
        }
        removed
    }

    /// Revokes every grant of `kind`. Returns the number removed.
    pub fn revoke_all(&mut self, kind: GrantKind) -> usize {
        let before = self.grants.len();
        self.grants.retain(|g| g.kind != kind);
        let removed = before - self.grants.len();
        if removed > 0 {
            self.save();
        }
        removed
    }

    pub fn list(&self, kind: GrantKind) -> Vec<&PortalGrant> {
        self.grants.iter().filter(|g| g.kind == kind).collect()
    }

    fn sign(&self, grant: &PortalGrant) -> String {
        let mac = mac_for(&self.secret, grant.kind, &grant.id, &grant.app_id, grant.mask, grant.cast.as_deref())
            .finalize()
            .into_bytes();
        let signed = SignedRestore {
            v: VERSION,
            id: grant.id.clone(),
            kind: grant.kind,
            app_id: grant.app_id.clone(),
            mask: grant.mask,
            cast: grant.cast.clone(),
            mac: hex_encode(&mac),
        };
        serde_json::to_string(&signed).expect("SignedRestore serializes")
    }

    fn save(&self) {
        let path = self.dir.join(GRANTS_FILE);
        let file = GrantFile { grants: self.grants.clone() };
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(&self.dir)?;
            let tmp = path.with_extension("json.new");
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(serde_json::to_string_pretty(&file)?.as_bytes())?;
            f.write_all(b"\n")?;
            std::fs::rename(tmp, &path)
        };
        if let Err(err) = write() {
            tracing::warn!(path = %path.display(), %err, "cannot save portal grants");
        }
    }
}

fn load_or_create_secret(dir: &Path) -> [u8; 32] {
    let path = dir.join(SECRET_FILE);
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(key) = <[u8; 32]>::try_from(bytes.as_slice())
    {
        return key;
    }
    let key = random_bytes::<32>();
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{SECRET_FILE}.new"));
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(&key)?;
        std::fs::rename(tmp, &path)
    };
    if let Err(err) = write() {
        tracing::warn!(path = %path.display(), %err, "cannot persist portal secret, keeping ephemeral key in memory");
    }
    key
}

fn load_grants(path: &Path) -> Vec<PortalGrant> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %path.display(), %err, "cannot read portal grants");
            }
            return Vec::new();
        }
    };
    match serde_json::from_str::<GrantFile>(&text) {
        Ok(file) => file.grants,
        Err(err) => {
            let aside = path.with_extension("json.broken");
            tracing::warn!(%err, "cannot parse portal grants, starting anew; old file at {}", aside.display());
            let _ = std::fs::rename(path, aside);
            Vec::new()
        }
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    let mut filled = 0;
    while filled < N {
        match rustix::rand::getrandom(&mut buf[filled..], rustix::rand::GetRandomFlags::empty()) {
            Ok(n) => filled += n,
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => panic!("kernel getrandom failed: {err}"),
        }
    }
    buf
}

fn mac_for(secret: &[u8; 32], kind: GrantKind, id: &str, app_id: &str, mask: u32, cast: Option<&str>) -> HmacSha256 {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(&VERSION.to_be_bytes());
    update_field(&mut mac, kind.tag().as_bytes());
    update_field(&mut mac, id.as_bytes());
    update_field(&mut mac, app_id.as_bytes());
    mac.update(&mask.to_be_bytes());
    match cast {
        Some(c) => {
            mac.update(&[1]);
            update_field(&mut mac, c.as_bytes());
        }
        None => mac.update(&[0]),
    }
    mac
}

fn update_field(mac: &mut HmacSha256, bytes: &[u8]) {
    mac.update(&(bytes.len() as u64).to_be_bytes());
    mac.update(bytes);
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode_32(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = (nibble(bytes[2 * i])? << 4) | nibble(bytes[2 * i + 1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn grants_sign_verify_persist_and_revoke() {
        let dir = std::env::temp_dir().join(format!("ri3-grants-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = PortalGrants::load(dir.clone());

        let (id, token) = store.issue(
            GrantKind::RemoteDesktop,
            "com.example.App",
            3,
            Some("{\"kind\":\"output\",\"output\":\"OUT-1\"}".into()),
        );

        // Secret and grants files are 0600.
        assert_eq!(std::fs::metadata(dir.join(SECRET_FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(dir.join(GRANTS_FILE)).unwrap().permissions().mode() & 0o777, 0o600);

        // Valid verification (exact mask or subset).
        assert_eq!(store.verify(GrantKind::RemoteDesktop, "com.example.App", 3, &token).unwrap().id, id);
        assert_eq!(store.verify(GrantKind::RemoteDesktop, "com.example.App", 1, &token).unwrap().id, id);

        // Rejects wrong app_id, escalated mask, wrong kind, and tampered MAC or fields.
        assert!(store.verify(GrantKind::RemoteDesktop, "com.evil.App", 3, &token).is_none());
        assert!(store.verify(GrantKind::RemoteDesktop, "com.example.App", 7, &token).is_none());
        assert!(store.verify(GrantKind::InputCapture, "com.example.App", 3, &token).is_none());
        let tampered_mask = token.replace("\"mask\":3", "\"mask\":7");
        assert!(store.verify(GrantKind::RemoteDesktop, "com.example.App", 3, &tampered_mask).is_none());
        let forged = "{\"kind\":\"remote_desktop\",\"devices\":7}";
        assert!(store.verify(GrantKind::RemoteDesktop, "com.example.App", 1, forged).is_none());

        // Reloading from disk preserves secret and grants.
        let mut reloaded = PortalGrants::load(dir.clone());
        assert_eq!(reloaded.verify(GrantKind::RemoteDesktop, "com.example.App", 3, &token).unwrap().id, id);

        // Revoking invalidates the token even though its MAC is still cryptographically valid.
        assert!(reloaded.revoke_by_id(&id));
        assert!(reloaded.verify(GrantKind::RemoteDesktop, "com.example.App", 3, &token).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
