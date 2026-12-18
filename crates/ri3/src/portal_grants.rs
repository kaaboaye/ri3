//! HMAC-SHA256-signed restore tokens and persistent grant store for security-sensitive portals
//! (`RemoteDesktop` and `InputCapture`).
//!
//! A secret 256-bit key lives in `$XDG_STATE_HOME/ri3/portal-secret` (mode `0600`) and active remembered
//! grants live in `$XDG_STATE_HOME/ri3/portal-grants.json` (mode `0600`). Every `restore_data` blob returned
//! to `xdg-desktop-portal` is authenticated with HMAC-SHA256 over the grant id, portal kind, `app_id`,
//! granted device/capability mask, and optional ScreenCast target, and is accepted only while that grant
//! remains in `portal-grants.json`.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
        let expected = compute_mac(&self.secret, parsed.kind, &parsed.id, &parsed.app_id, parsed.mask, parsed.cast.as_deref());
        if !ct_eq(&mac_bytes, &expected) {
            return None;
        }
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
        let mac = compute_mac(&self.secret, grant.kind, &grant.id, &grant.app_id, grant.mask, grant.cast.as_deref());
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
    if let Ok(mut f) = std::fs::File::open("/dev/urandom")
        && f.read_exact(&mut buf).is_ok()
    {
        return buf;
    }
    // Fallback should never trigger on Linux, but avoid all-zeros if /dev/urandom were unavailable.
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0x9e37_79b9_7f4a_7c15u64, |d| d.as_nanos() as u64);
    seed ^= u64::from(std::process::id()).rotate_left(17);
    for chunk in buf.chunks_mut(8) {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let bytes = seed.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
    buf
}

fn compute_mac(secret: &[u8; 32], kind: GrantKind, id: &str, app_id: &str, mask: u32, cast: Option<&str>) -> [u8; 32] {
    let mut msg = Vec::with_capacity(64 + id.len() + app_id.len() + cast.map_or(0, str::len));
    msg.extend_from_slice(&VERSION.to_be_bytes());
    push_field(&mut msg, kind.tag().as_bytes());
    push_field(&mut msg, id.as_bytes());
    push_field(&mut msg, app_id.as_bytes());
    msg.extend_from_slice(&mask.to_be_bytes());
    match cast {
        Some(c) => {
            msg.push(1);
            push_field(&mut msg, c.as_bytes());
        }
        None => msg.push(0),
    }
    hmac_sha256(secret, &msg)
}

fn push_field(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    buf.extend_from_slice(bytes);
}

fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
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

// ----- Pure-Rust FIPS 180-4 SHA-256 and RFC 2104 HMAC-SHA256 (avoids extra crate dependencies) -----

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha256(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = Vec::with_capacity(64 + msg.len());
    let mut opad = [0u8; 64 + 32];
    for i in 0..64 {
        ipad.push(key_block[i] ^ 0x36);
        opad[i] = key_block[i] ^ 0x5c;
    }
    ipad.extend_from_slice(msg);
    let inner = sha256(&ipad);
    opad[64..].copy_from_slice(&inner);
    sha256(&opad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn sha256_and_hmac_match_rfc_4231_vectors() {
        assert_eq!(
            hex_encode(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // RFC 4231 Test Case 1
        assert_eq!(
            hex_encode(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // RFC 4231 Test Case 2
        assert_eq!(
            hex_encode(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 4231 Test Case 3
        assert_eq!(
            hex_encode(&hmac_sha256(&[0xaa; 20], &[0xdd; 50])),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
    }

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
