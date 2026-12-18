//! HMAC-SHA256-signed restore tokens and persistent grant store for security-sensitive portals
//! (`RemoteDesktop` and `InputCapture`).
//!
//! A secret 256-bit key lives in `$XDG_STATE_HOME/ri3/portal-secret` (mode `0600`) and active remembered
//! grants live in `$XDG_STATE_HOME/ri3/portal-grants.json` (mode `0600`). Every `restore_data` blob returned
//! to `xdg-desktop-portal` is authenticated with HMAC-SHA256 over the grant id, portal kind, `app_id`,
//! granted device/capability mask, and optional ScreenCast target, and is accepted only while that grant
//! remains in `portal-grants.json`.
//!
//! This keeps apps in a sandbox (Flatpak, snap), which cannot see these files, from making up or widening a grant,
//! and keeps a grant the user revoked revoked. It is no barrier against programs of the same user outside a sandbox:
//! the files are theirs, so such a program can add a grant and sign `restore_data` with the key. It need not, though:
//! ri3's IPC socket (`exec`, as in i3), the config file and `~/.profile` already let it do anything. The boundary is
//! the sandbox and the user's consent, not file permissions; the mode and the checks on read only keep out other
//! users, symlinks and damaged files.

use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

const SECRET_FILE: &str = "portal-secret";
const GRANTS_FILE: &str = "portal-grants.json";
const VERSION: u32 = 1;
/// Cap on state file size read from disk (prevents unbounded allocations on corrupt/malicious files).
const MAX_STATE_FILE_BYTES: u64 = 1024 * 1024;
/// The most `restore_data` ri3 reads (it comes back from xdg-desktop-portal's permission store). What ri3 writes is
/// far less: a signed grant of a few hundred bytes, with a screen cast's choice (an output, or a window's app id and
/// title, or a group's layout summary) at most a few KiB.
pub const MAX_RESTORE_DATA: usize = 16 * 1024;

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

    /// Creates and durably persists a new remembered grant, returning `(grant_id, signed_restore_data)`.
    pub fn issue(
        &mut self,
        kind: GrantKind,
        app_id: &str,
        mask: u32,
        cast: Option<String>,
    ) -> Result<(String, String), String> {
        let id = hex_encode(&random_bytes::<16>());
        let grant = PortalGrant { id: id.clone(), kind, app_id: app_id.to_string(), mask, cast };
        let signed = self.sign(&grant);
        self.grants.push(grant);
        if let Err(err) = self.save() {
            self.grants.pop();
            return Err(err);
        }
        Ok((id, signed))
    }

    /// Re-encodes an existing grant as signed `restore_data` (used when restoring without duplicating the entry).
    pub fn resign(&self, grant: &PortalGrant) -> String {
        self.sign(grant)
    }

    /// Verifies the HMAC-SHA256 signature, `kind`, `app_id`, requested `mask` subset, and active grant-store entry.
    pub fn verify(&self, kind: GrantKind, app_id: &str, requested_mask: u32, data: &str) -> Option<&PortalGrant> {
        if data.len() > MAX_RESTORE_DATA {
            return None;
        }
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

    /// Revokes one grant by id. Always removes the grant from memory (so it stays revoked until restart),
    /// and returns `Ok(true)` only once the updated store has been durably synced to disk.
    pub fn revoke_by_id(&mut self, id: &str) -> Result<bool, String> {
        let before = self.grants.len();
        self.grants.retain(|g| g.id != id);
        if self.grants.len() == before {
            return Ok(false);
        }
        self.save()?;
        Ok(true)
    }

    /// Revokes every grant of `kind` for `app_id`. Always removes from memory; returns `Ok(n)` only after durable save.
    pub fn revoke_by_app(&mut self, kind: GrantKind, app_id: &str) -> Result<usize, String> {
        let before = self.grants.len();
        self.grants.retain(|g| !(g.kind == kind && g.app_id == app_id));
        let removed = before - self.grants.len();
        if removed == 0 {
            return Ok(0);
        }
        self.save()?;
        Ok(removed)
    }

    /// Revokes every grant of `kind`. Always removes from memory; returns `Ok(n)` only after durable save.
    pub fn revoke_all(&mut self, kind: GrantKind) -> Result<usize, String> {
        let before = self.grants.len();
        self.grants.retain(|g| g.kind != kind);
        let removed = before - self.grants.len();
        if removed == 0 {
            return Ok(0);
        }
        self.save()?;
        Ok(removed)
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

    fn save(&self) -> Result<(), String> {
        let path = self.dir.join(GRANTS_FILE);
        let file = GrantFile { grants: self.grants.clone() };
        let mut bytes = serde_json::to_vec_pretty(&file).map_err(|err| format!("serialize grants failed: {err}"))?;
        bytes.push(b'\n');
        write_private_atomic(&self.dir, &path, &bytes).inspect_err(|err| {
            tracing::error!(path = %path.display(), %err, "cannot durably save portal grants");
        })
    }
}

/// Validates that an already-open file is a regular file owned by the current effective UID with exact mode `0600`.
fn validate_private_file(file: &std::fs::File, path: &Path) -> Result<(), String> {
    let meta = file.metadata().map_err(|err| format!("stat {} failed: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        return Err(format!("{} is owned by uid {}, expected {euid}", path.display(), meta.uid()));
    }
    let mode = meta.mode() & 0o777;
    if mode != 0o600 {
        return Err(format!("{} has mode {:04o}, expected 0600", path.display(), mode));
    }
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(format!("{} exceeds maximum size ({MAX_STATE_FILE_BYTES} bytes)", path.display()));
    }
    Ok(())
}

/// Opens `path` with `O_NOFOLLOW`, validates ownership and `0600` permissions via `fstat`, and reads its contents.
fn read_private_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let mut file = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("open {} failed: {err}", path.display())),
    };
    validate_private_file(&file, path)?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|err| format!("read {} failed: {err}", path.display()))?;
    Ok(Some(buf))
}

/// Writes `data` atomically to `path` via a random temporary file created with `O_CREAT|O_EXCL|O_NOFOLLOW` (`0600`),
/// calls `fsync` on the file, renames it into place, and calls `fsync` on the containing directory.
fn write_private_atomic(dir: &Path, path: &Path, data: &[u8]) -> Result<(), String> {
    if !dir.exists() {
        std::fs::create_dir_all(dir).map_err(|err| format!("create_dir_all {} failed: {err}", dir.display()))?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let dir_file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .map_err(|err| format!("open dir {} failed: {err}", dir.display()))?;

    let tmp = dir.join(format!(".portal-{}.tmp", hex_encode(&random_bytes::<8>())));
    let write_and_sync = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    };
    if let Err(err) = write_and_sync() {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write temp file {} failed: {err}", tmp.display()));
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename {} -> {} failed: {err}", tmp.display(), path.display()));
    }
    dir_file.sync_all().map_err(|err| format!("fsync dir {} failed: {err}", dir.display()))?;
    Ok(())
}

fn load_or_create_secret(dir: &Path) -> [u8; 32] {
    let path = dir.join(SECRET_FILE);
    match read_private_file(&path) {
        Ok(Some(bytes)) => {
            if let Ok(key) = <[u8; 32]>::try_from(bytes.as_slice()) {
                return key;
            }
            tracing::warn!(path = %path.display(), len = bytes.len(), "portal secret has invalid length; rotating");
        }
        Ok(None) => {}
        Err(err) => {
            // Reject symlinks, wrong owner, or permissions != 0600; keep a fresh ephemeral key in memory so
            // no token signed by an untrusted file can verify.
            tracing::error!(path = %path.display(), %err, "refusing untrusted portal secret; using ephemeral key");
            return random_bytes::<32>();
        }
    }
    let key = random_bytes::<32>();
    if let Err(err) = write_private_atomic(dir, &path, &key) {
        tracing::warn!(path = %path.display(), %err, "cannot persist portal secret, keeping ephemeral key in memory");
    }
    key
}

fn load_grants(path: &Path) -> Vec<PortalGrant> {
    let bytes = match read_private_file(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Vec::new(),
        Err(err) => {
            tracing::error!(path = %path.display(), %err, "refusing untrusted portal grants file");
            return Vec::new();
        }
    };
    match serde_json::from_slice::<GrantFile>(&bytes) {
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

        let (id, token) = store
            .issue(
                GrantKind::RemoteDesktop,
                "com.example.App",
                3,
                Some("{\"kind\":\"output\",\"output\":\"OUT-1\"}".into()),
            )
            .unwrap();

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
        // Nothing longer than MAX_RESTORE_DATA is parsed, even a valid token with blanks after it.
        let padded = format!("{token}{}", " ".repeat(MAX_RESTORE_DATA));
        assert!(store.verify(GrantKind::RemoteDesktop, "com.example.App", 3, &padded).is_none());

        // Reloading from disk preserves secret and grants.
        let mut reloaded = PortalGrants::load(dir.clone());
        assert_eq!(reloaded.verify(GrantKind::RemoteDesktop, "com.example.App", 3, &token).unwrap().id, id);

        // Revoking invalidates the token even though its MAC is still cryptographically valid.
        assert_eq!(reloaded.revoke_by_id(&id), Ok(true));
        assert!(reloaded.verify(GrantKind::RemoteDesktop, "com.example.App", 3, &token).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grants_reject_wrong_permissions_and_symlinks_and_propagate_write_errors() {
        let dir = std::env::temp_dir().join(format!("ri3-grants-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = PortalGrants::load(dir.clone());
        let (id, token) = store.issue(GrantKind::InputCapture, "org.test.Kvm", 3, None).unwrap();

        // 1. Wrong permissions (0644) on portal-grants.json must be rejected on load.
        std::fs::set_permissions(dir.join(GRANTS_FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
        let bad_perms = PortalGrants::load(dir.clone());
        assert!(bad_perms.verify(GrantKind::InputCapture, "org.test.Kvm", 3, &token).is_none());
        std::fs::set_permissions(dir.join(GRANTS_FILE), std::fs::Permissions::from_mode(0o600)).unwrap();

        // 2. Wrong permissions (0644) on portal-secret must be rejected (ephemeral key refuses old token).
        std::fs::set_permissions(dir.join(SECRET_FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
        let bad_secret = PortalGrants::load(dir.clone());
        assert!(bad_secret.verify(GrantKind::InputCapture, "org.test.Kvm", 3, &token).is_none());
        std::fs::set_permissions(dir.join(SECRET_FILE), std::fs::Permissions::from_mode(0o600)).unwrap();

        // 3. Symlink at portal-grants.json must be rejected on load.
        let real_copy = dir.join("real-grants.json");
        std::fs::rename(dir.join(GRANTS_FILE), &real_copy).unwrap();
        std::os::unix::fs::symlink(&real_copy, dir.join(GRANTS_FILE)).unwrap();
        let symlink_store = PortalGrants::load(dir.clone());
        assert!(symlink_store.verify(GrantKind::InputCapture, "org.test.Kvm", 3, &token).is_none());
        std::fs::remove_file(dir.join(GRANTS_FILE)).unwrap();
        std::fs::rename(&real_copy, dir.join(GRANTS_FILE)).unwrap();

        // 4. Write error on revocation must return Err while keeping the grant revoked in memory.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Only run read-only dir check when not running as root (root bypasses DAC mode 0500).
        if unsafe { libc::geteuid() } != 0 {
            let err = store.revoke_by_id(&id);
            assert!(err.is_err(), "revoke must propagate disk write failure");
            assert!(store.verify(GrantKind::InputCapture, "org.test.Kvm", 3, &token).is_none(), "must stay revoked in memory");
            // Issuing into read-only dir must also fail without keeping an unpersisted grant in memory.
            assert!(store.issue(GrantKind::RemoteDesktop, "org.test.Fail", 1, None).is_err());
            assert!(store.list(GrantKind::RemoteDesktop).is_empty());
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
