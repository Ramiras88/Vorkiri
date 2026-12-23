//! One immutable server per process. Pin the exact public bundle before restoring
//! settings, credentials or routes. A profile is NOT an invitation or a private key.
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::{RootCertStore, pki_types::CertificateDer};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, net::SocketAddrV4, path::PathBuf, sync::OnceLock};

const MAX: u64 = 96 * 1024;
const INVALID: &str = "Профиль сервера не выбран или не прошёл проверку. Подключение отменено.";
static ACTIVE: OnceLock<Server> = OnceLock::new();

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    endpoint: String,
    roots: Vec<String>,
    host: Option<String>,
    friend: Option<String>,
}
struct Server {
    id: String,
    endpoint: String,
    roots: RootCertStore,
    host: Option<Vec<u8>>,
    friend: Option<Vec<u8>>,
}
fn certificate(value: String) -> Result<Vec<u8>, &'static str> {
    let der = STANDARD.decode(value).map_err(|_| INVALID)?;
    if !(128..=16384).contains(&der.len()) {
        return Err(INVALID);
    }
    let mut check = RootCertStore::empty();
    check.add(CertificateDer::from(der.as_slice())).map_err(|_| INVALID)?;
    Ok(der)
}
fn valid_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn parse(id: String, data: &[u8]) -> Result<Server, &'static str> {
    if data.len() as u64 > MAX || Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect::<String>() != id {
        return Err(INVALID);
    }
    let bundle: Bundle = serde_json::from_slice(data).map_err(|_| INVALID)?;
    let addr: SocketAddrV4 = bundle.endpoint.strip_prefix("https://").ok_or(INVALID)?.parse().map_err(|_| INVALID)?;
    if addr.port() == 0
        || addr.ip().is_unspecified()
        || addr.ip().is_multicast()
        || addr.ip().is_broadcast()
        || bundle.endpoint != format!("https://{addr}")
        || !(1..=2).contains(&bundle.roots.len())
    {
        return Err(INVALID);
    }
    let mut roots = RootCertStore::empty();
    for value in bundle.roots {
        roots.add(CertificateDer::from(certificate(value)?)).map_err(|_| INVALID)?;
    }
    Ok(Server {
        id,
        endpoint: bundle.endpoint,
        roots,
        host: bundle.host.map(certificate).transpose()?,
        friend: bundle.friend.map(certificate).transpose()?,
    })
}
/// VORKIRI_SERVER is an out-of-band public SHA-256 pin, never a path or an address.
pub fn activate() -> Result<(), &'static str> {
    let id = std::env::var("VORKIRI_SERVER").map_err(|_| INVALID)?;
    activate_pin(id)
}
/// Used by the same-image helper after validating its parent.
pub fn activate_pin(id: String) -> Result<(), &'static str> {
    let server = read_pinned(id)?;
    ACTIVE.set(server).map_err(|_| INVALID)
}
/// Read-only preview; activation reopens and revalidates the file against the same pin.
pub fn preview(id: &str) -> Result<String, &'static str> {
    Ok(read_pinned(id.to_owned())?.endpoint)
}
fn read_pinned(id: String) -> Result<Server, &'static str> {
    if ACTIVE.get().is_some() || !valid_id(&id) {
        return Err(INVALID);
    }
    let root = PathBuf::from(std::env::var_os("APPDATA").ok_or(INVALID)?);
    if !root.is_absolute() {
        return Err(INVALID);
    }
    let file = File::open(root.join("VorkiriServers").join(format!("{id}.json"))).map_err(|_| INVALID)?;
    if !file.metadata().map_err(|_| INVALID)?.is_file() {
        return Err(INVALID);
    }
    let mut data = Vec::new();
    file.take(MAX + 1).read_to_end(&mut data).map_err(|_| INVALID)?;
    parse(id, &data)
}
/// The trusted pin must come from outside the bundle. This is also the in-memory
/// entry point for the desktop test harness (no user profile on disk).
pub fn activate_bytes(id: String, data: &[u8]) -> Result<(), &'static str> {
    ACTIVE.set(parse(id, data)?).map_err(|_| INVALID)
}
pub fn id() -> Option<&'static str> {
    ACTIVE.get().map(|s| s.id.as_str())
}
pub fn endpoint() -> &'static str {
    #[cfg(test)]
    if ACTIVE.get().is_none() {
        return "https://192.0.2.1:18443";
    }
    ACTIVE.get().map_or("", |s| s.endpoint.as_str())
}
pub(crate) fn roots() -> Result<RootCertStore, &'static str> {
    #[cfg(test)]
    if ACTIVE.get().is_none() {
        return Ok(RootCertStore::empty());
    }
    ACTIVE.get().map(|s| s.roots.clone()).ok_or(INVALID)
}
pub(crate) fn leaf(role: &str) -> Option<Vec<u8>> {
    let s = ACTIVE.get()?;
    match role {
        "Host" => s.host.clone(),
        "Friend" => s.friend.clone(),
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selectors_are_not_paths() {
        assert!(valid_id(&"a1".repeat(32)));
        for s in ["A".repeat(64), "a".repeat(63), "../".repeat(22), "0".repeat(63) + "/"] {
            assert!(!valid_id(&s));
        }
    }
}
