//! Installer handoff, before any server or route has been selected.

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sivryn_client_core::server_profile;
use sivryn_protocol::{ChannelId, GuildId, UserId, model::ChannelKind, permissions::Permissions};
use std::{collections::HashSet, net::Ipv4Addr, path::PathBuf, time::Duration};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_RAW: usize = 132 * 1024;
const MAX_PUBLIC: usize = 96 * 1024;
const BAD: &str = "Некорректный ответ установщика. Профиль не сохранён.";
const CERT: &str = "Не удалось проверить сертификаты сервера и ключи доступа.";
const CODE: &str = "Установщик вернул неверные или повторяющиеся коды доступа.";
const GROUP: &str = "Не подтверждены права владельца и друга или общие текстовый и голосовой каналы.";
const SAVE: &str = "Не удалось сохранить и проверить публичный профиль сервера.";
// RFC 8410: Ed25519 PrivateKeyInfo v0, no parameters, nested 32-byte seed.
const PKCS8: &[u8] = b"\x30\x2e\x02\x01\x00\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20";

pub(crate) struct Receipt {
    pub pin: String,
    pub owner: String,
    pub friend: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    bundle: String,
    owner: String,
    friend: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    endpoint: String,
    roots: [String; 1],
    host: String,
    friend: String,
}

struct Access {
    code: String,
    key: Vec<u8>,
    password: String,
}

struct Parsed {
    bytes: Vec<u8>,
    bundle: Bundle,
    host: Access,
    friend: Access,
}

fn access(code: String, role: &str) -> Result<Access, &'static str> {
    let mut parts = code.split('.');
    let (Some("VK1"), Some(name), Some(key), Some(password), None) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(CODE);
    };
    if name != role || key.len() != 64 || password.len() != 36 || URL_SAFE_NO_PAD.decode(password).is_err() {
        return Err(CODE);
    }
    let key = URL_SAFE_NO_PAD.decode(key).map_err(|_| CODE)?;
    if key.len() != 48 || !key.starts_with(PKCS8) {
        return Err(CODE);
    }
    Ok(Access { password: password.to_owned(), key, code })
}

fn object<T: serde::de::DeserializeOwned>(bytes: &[u8], max: usize) -> Result<T, &'static str> {
    // Deriving Deserialize on a struct also permits a positional JSON array.
    if bytes.len() > max || !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(BAD);
    }
    serde_json::from_slice(bytes).map_err(|_| BAD)
}

fn parse(raw: &[u8], ip: Ipv4Addr) -> Result<Parsed, &'static str> {
    let env: Envelope = object(raw, MAX_RAW)?;
    let bytes = STANDARD.decode(env.bundle).map_err(|_| BAD)?;
    let bundle: Bundle = object(&bytes, MAX_PUBLIC)?;
    if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() || bundle.endpoint != format!("https://{ip}:18443")
    {
        return Err("Адрес в профиле не совпадает с выбранным сервером.");
    }
    let host = access(env.owner, "Host")?;
    let friend = access(env.friend, "Friend")?;
    if host.key == friend.key || host.password == friend.password {
        return Err(CODE);
    }
    let root = &bundle.roots[0];
    if root == &bundle.host || root == &bundle.friend || bundle.host == bundle.friend {
        return Err(CERT);
    }
    for encoded in [root, &bundle.host, &bundle.friend] {
        let der = STANDARD.decode(encoded).map_err(|_| CERT)?;
        if !(128..=16384).contains(&der.len()) {
            return Err(CERT);
        }
        // Do not publish a seed or password hidden in a certificate extension.
        for account in [&host, &friend] {
            let key_text = URL_SAFE_NO_PAD.encode(&account.key);
            let pass = URL_SAFE_NO_PAD.decode(&account.password).map_err(|_| CODE)?;
            for secret in
                [&account.key[PKCS8.len()..], key_text.as_bytes(), account.password.as_bytes(), pass.as_slice()]
            {
                if der.windows(secret.len()).any(|part| part == secret)
                    || encoded.as_bytes().windows(secret.len()).any(|part| part == secret)
                {
                    return Err(BAD);
                }
            }
        }
    }
    Ok(Parsed { bytes, bundle, host, friend })
}

fn client(root: &str, leaf: &str, key: &[u8]) -> Result<Client, &'static str> {
    sivryn_client_core::install_crypto_provider();
    let ca = reqwest::Certificate::from_der(&STANDARD.decode(root).map_err(|_| CERT)?).map_err(|_| CERT)?;
    let pem = format!(
        "-----BEGIN {cert}-----\n{leaf}\n-----END CERTIFICATE-----\n-----BEGIN {key_label}-----\n{}\n-----END PRIVATE KEY-----\n",
        STANDARD.encode(key),
        cert = "CERTIFICATE",
        key_label = "PRIVATE KEY"
    );
    let identity = reqwest::Identity::from_pem(pem.as_bytes()).map_err(|_| CERT)?;
    Client::builder()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .tls_backend_rustls()
        .tls_sslkeylogfile(false)
        .tls_version_min(reqwest::tls::Version::TLS_1_3)
        .tls_version_max(reqwest::tls::Version::TLS_1_3)
        .tls_certs_only([ca])
        .identity(identity)
        .build()
        .map_err(|_| CERT)
}

#[derive(Deserialize)]
struct Token {
    token: String,
}
#[derive(Deserialize)]
struct Login {
    user: Account,
}
#[derive(Deserialize)]
struct Account {
    id: UserId,
    username: String,
}
#[derive(Deserialize)]
struct View {
    guild: Guild,
    permissions: Permissions,
    channels: Vec<Channel>,
}
#[derive(Deserialize)]
struct Guild {
    id: GuildId,
    owner_id: UserId,
}
#[derive(Deserialize)]
struct Channel {
    id: ChannelId,
    guild_id: GuildId,
    kind: ChannelKind,
}

// The API exposes guild ownership and the caller's guild permissions, not
// users.is_admin. Never create an instance invitation to probe that DB flag.
fn common(host: UserId, owners: &[View], friend: UserId, guests: &[View]) -> bool {
    fn consistent(views: &[View]) -> bool {
        let mut guilds = HashSet::new();
        let mut channels = HashSet::new();
        views.iter().all(|v| {
            guilds.insert(v.guild.id) && v.channels.iter().all(|c| c.guild_id == v.guild.id && channels.insert(c.id))
        })
    }
    if host == friend || !consistent(owners) || !consistent(guests) {
        return false;
    }
    owners.iter().any(|a| {
        a.guild.owner_id == host
            && a.permissions.contains(Permissions::ADMINISTRATOR)
            && guests.iter().any(|b| {
                a.guild.id == b.guild.id
                    && b.guild.owner_id == host
                    && !b.permissions.contains(Permissions::ADMINISTRATOR)
                    && [ChannelKind::Text, ChannelKind::Voice].into_iter().all(|kind| {
                        a.channels
                            .iter()
                            .any(|x| x.kind == kind && b.channels.iter().any(|y| y.id == x.id && y.kind == kind))
                    })
            })
    })
}

async fn response(request: RequestBuilder, limit: usize, error: &'static str) -> Result<Vec<u8>, &'static str> {
    let mut res = request.send().await.map_err(|_| error)?;
    if res.status() != StatusCode::OK || res.content_length().is_some_and(|n| n > limit as u64) {
        return Err(error);
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| error)? {
        if chunk.len() > limit - body.len() {
            return Err(error);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn verify(
    client: &Client,
    endpoint: &str,
    role: &str,
    password: &str,
) -> Result<(UserId, Vec<View>), &'static str> {
    let error = if role == "Host" {
        "Сервер не подтвердил защищённый вход владельца (Host)."
    } else {
        "Сервер не подтвердил защищённый вход друга (Friend)."
    };
    let api = format!("{endpoint}/api/v1");
    let login =
        client.post(format!("{api}/auth/login")).json(&serde_json::json!({"username": role, "password": password}));
    let data = response(login, 16 * 1024, error).await?;
    let Token { token } = object(&data, 16 * 1024).map_err(|_| error)?;
    if token.len() != 43 || URL_SAFE_NO_PAD.decode(&token).is_err() {
        return Err(error);
    }
    // Once we have a usable token, log out even on a bad identity, timeout,
    // oversized body, or protocol error. No session enters the global client.
    let result = async {
        let Login { user } = object(&data, 16 * 1024).map_err(|_| error)?;
        if user.username != role {
            return Err(error);
        }
        let request = client.get(format!("{api}/guilds")).bearer_auth(&token);
        let body = response(request, 256 * 1024, GROUP).await?;
        let views: Vec<View> = serde_json::from_slice(&body).map_err(|_| GROUP)?;
        Ok((user.id, views))
    }
    .await;
    let logout = client.post(format!("{api}/auth/logout")).bearer_auth(&token).send().await;
    if !logout.is_ok_and(|r| r.status() == StatusCode::NO_CONTENT) {
        return Err("Сервер не подтвердил завершение проверочного сеанса.");
    }
    result
}

pub(crate) async fn accept(raw: &[u8], ip: Ipv4Addr) -> Result<Receipt, &'static str> {
    let Parsed { bytes, bundle, host, friend } = parse(raw, ip)?;
    // Build both isolated rustls configurations (including key matching)
    // before submitting either password. Never call pilot::configure here.
    let owner_client = client(&bundle.roots[0], &bundle.host, &host.key)?;
    let friend_client = client(&bundle.roots[0], &bundle.friend, &friend.key)?;
    let (a, owners) = verify(&owner_client, &bundle.endpoint, "Host", &host.password).await?;
    let (b, guests) = verify(&friend_client, &bundle.endpoint, "Friend", &friend.password).await?;
    if !common(a, &owners, b, &guests) {
        return Err(GROUP);
    }
    let pin = save_public(&bytes, &bundle.endpoint)?;
    Ok(Receipt { pin, owner: portable(&bytes, &host.code), friend: portable(&bytes, &friend.code) })
}

#[cfg(test)]
pub(crate) async fn reopen(receipt: &Receipt) -> Result<(), &'static str> {
    // Real invitation round-trip after SSH exit. No Windows keyring or system clipboard.
    for (role, pass) in [("Host", &receipt.owner), ("Friend", &receipt.friend)] {
        let pin = import_pass(pass)?;
        if pin != receipt.pin {
            return Err(BAD);
        }
        let (bytes, _) = split_pass(pass)?;
        let bundle: Bundle = object(&bytes, MAX_PUBLIC)?;
        let identity = access(pass_for(pass, Some(&pin))?.to_owned(), role)?;
        let leaf = if role == "Host" { &bundle.host } else { &bundle.friend };
        let tls = client(&bundle.roots[0], leaf, &identity.key)?;
        let (id, views) = verify(&tls, &bundle.endpoint, role, &identity.password).await?;
        if views.len() != 1 || (views[0].guild.owner_id == id) != (role == "Host") {
            return Err(GROUP);
        }
    }
    println!("INSTALL_PASSES_REOPENED_AFTER_SSH");
    Ok(())
}

fn pin_for(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}
fn portable(bytes: &[u8], code: &str) -> String {
    format!("VK3.{}.{code}", URL_SAFE_NO_PAD.encode(bytes))
}
fn split_pass(input: &str) -> Result<(Vec<u8>, &str), &'static str> {
    if input.len() > MAX_RAW {
        return Err(CODE);
    }
    let (public, code) = input.trim().strip_prefix("VK3.").and_then(|v| v.split_once('.')).ok_or(CODE)?;
    let bytes = URL_SAFE_NO_PAD.decode(public).map_err(|_| CODE)?;
    let role = if code.starts_with("VK1.Host.") { "Host" } else { "Friend" };
    access(code.to_string(), role)?;
    Ok((bytes, code))
}
pub(crate) fn pass_for<'a>(input: &'a str, expected: Option<&str>) -> Result<&'a str, &'static str> {
    if !input.trim().starts_with("VK3.") {
        return Ok(input);
    }
    let (bytes, code) = split_pass(input)?;
    if expected != Some(pin_for(&bytes).as_str()) {
        return Err("Код относится к другому серверу. Проверьте выбранный профиль.");
    }
    Ok(code)
}
// Keep only the public bundle between paste and confirmation. No credentials in UI state.
pub(crate) struct PendingProfile {
    bytes: Vec<u8>,
    endpoint: String,
}
impl PendingProfile {
    pub(crate) fn save(&self) -> Result<String, &'static str> {
        save_public(&self.bytes, &self.endpoint)
    }
}
#[cfg(test)]
pub(crate) fn import_pass(input: &str) -> Result<String, &'static str> {
    prepare_pass(input)?.save()
}
pub(crate) fn prepare_pass(input: &str) -> Result<PendingProfile, &'static str> {
    let (bytes, code) = split_pass(input)?;
    let bundle: Bundle = object(&bytes, MAX_PUBLIC)?;
    let endpoint =
        bundle.endpoint.strip_prefix("https://").and_then(|v| v.parse::<std::net::SocketAddrV4>().ok()).ok_or(BAD)?;
    if endpoint.port() != 18443
        || bundle.endpoint != format!("https://{endpoint}")
        || endpoint.ip().is_unspecified()
        || endpoint.ip().is_multicast()
        || endpoint.ip().is_broadcast()
    {
        return Err(BAD);
    }
    let (role, leaf) = if code.starts_with("VK1.Host.") { ("Host", &bundle.host) } else { ("Friend", &bundle.friend) };
    let identity = access(code.to_string(), role)?;
    for value in [&bundle.roots[0], &bundle.host, &bundle.friend] {
        let cert = STANDARD.decode(value).map_err(|_| CERT)?;
        if !(128..=16384).contains(&cert.len())
            || cert.windows(32).any(|w| w == &identity.key[PKCS8.len()..])
            || value.contains(&identity.password)
        {
            return Err(CERT);
        }
        let mut roots = rustls::RootCertStore::empty();
        roots.add(rustls::pki_types::CertificateDer::from(cert)).map_err(|_| CERT)?;
    }
    let _ = client(&bundle.roots[0], leaf, &identity.key)?;
    Ok(PendingProfile { bytes, endpoint: bundle.endpoint })
}
fn save_public(bytes: &[u8], endpoint: &str) -> Result<String, &'static str> {
    let root = PathBuf::from(std::env::var_os("APPDATA").ok_or(SAVE)?);
    if !root.is_absolute() || server_profile::id().is_some() {
        return Err(SAVE);
    }
    let dir = root.join("VorkiriServers");
    fs::create_dir_all(&dir).map_err(|_| SAVE)?;
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(SAVE);
    }
    let pin = pin_for(bytes);
    publish(&dir.join(format!("{pin}.json")), bytes).map_err(|_| SAVE)?;
    if server_profile::preview(&pin).map_err(|_| SAVE)? != endpoint {
        return Err(SAVE);
    }
    Ok(pin)
}

// A hard link publishes a fully written file without rename's replace semantics.
// A concurrent publisher is acceptable only if the exact public bytes agree.
fn publish(path: &Path, data: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stage = path.with_extension(format!("{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut file = File::create_new(&stage)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        match fs::hard_link(&stage, path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            other => other,
        }
    })();
    fs::remove_file(stage)?;
    result?;
    if !path.symlink_metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut actual = Vec::new();
    File::open(path)?.take(data.len() as u64 + 1).read_to_end(&mut actual)?;
    if actual != data {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

    fn code(role: &str, seed: u8, pass: u8) -> String {
        let mut key = PKCS8.to_vec();
        key.extend([seed; 32]);
        format!("VK1.{role}.{}.{}", URL_SAFE_NO_PAD.encode(key), URL_SAFE_NO_PAD.encode([pass; 27]))
    }

    #[test]
    fn vk1_preserves_url_safe_password_and_checks_role_key_and_length() {
        let raw = code("Host", 255, 254);
        let item = access(raw.clone(), "Host").unwrap();
        assert!(item.code == raw && item.password == URL_SAFE_NO_PAD.encode([254; 27]));
        assert!(item.key[PKCS8.len()..] == [255; 32]);
        assert!(access(raw.clone(), "Friend").is_err());
        for bad in [
            raw.replace('_', "/"),
            raw.replace("MC4", "AAA"),
            format!("{raw}."),
            format!(" {raw}"),
            raw[..raw.len() - 1].to_owned(),
            raw + "=",
        ] {
            assert!(matches!(access(bad, "Host"), Err(CODE)));
        }
    }

    #[test]
    fn portable_is_bound_to_profile_and_role() {
        let bytes = serde_json::to_vec(&public()).unwrap();
        let friend = code("Friend", 6, 7);
        let guest = portable(&bytes, &friend);
        let pin = pin_for(&bytes);
        assert!(pass_for(&guest, Some(&pin)).unwrap() == friend);
        assert!(pass_for(&guest, None).is_err());
        assert!(pass_for(&guest, Some(&"1".repeat(64))).is_err());
        assert!(pass_for(&(guest.clone() + ".junk"), Some(&pin)).is_err());
        assert!(!guest.contains(&code("Host", 4, 5)));
        assert!(import_pass(&guest).is_err());
    }
    fn public() -> serde_json::Value {
        json!({"endpoint":"https://192.0.2.1:18443", "roots":[STANDARD.encode([1; 256])],
            "host": STANDARD.encode([2; 256]), "friend": STANDARD.encode([3; 256])})
    }

    fn envelope(data: &[u8]) -> serde_json::Value {
        json!({"bundle":STANDARD.encode(data), "owner":code("Host",4,5), "friend":code("Friend",6,7)})
    }

    #[test]
    fn preserves_public_bytes_but_rejects_non_certificates_before_login() {
        let mut data = serde_json::to_vec_pretty(&public()).unwrap();
        data.push(b'\n');
        let raw = envelope(&data).to_string();
        let parsed = parse(raw.as_bytes(), IP).unwrap();
        assert_eq!(parsed.bytes, data);
        assert!(client(&parsed.bundle.roots[0], &parsed.bundle.host, &parsed.host.key).is_err());
        assert!(parse(raw.as_bytes(), Ipv4Addr::LOCALHOST).is_err());
    }

    #[test]
    fn only_a_single_strict_object_at_each_layer() {
        let data = public().to_string();
        let env = envelope(data.as_bytes());
        let raw = env.to_string();
        for bad in [
            format!("{raw}{{}}"),
            format!("status\n{raw}"),
            raw.replacen('{', "{\"owner\":\"x\",", 1),
            raw.replacen('{', "{\"extra\":true,", 1),
            json!([env["bundle"], env["owner"], env["friend"]]).to_string(),
            format!("{raw}{}", " ".repeat(MAX_RAW)),
        ] {
            assert!(parse(bad.as_bytes(), IP).is_err());
        }
        for bad in [
            data.replacen('{', "{\"password\":\"x\",", 1),
            data.replacen('{', "{\"host\":\"x\",", 1),
            data.replace("18443", "18443/"),
            data.replace("18443", "18443@other"),
            data.replace("https", "http"),
            data.replace("18443", "443"),
            data.replace("[", "[\"x\","),
            data.replace("==", ""),
            format!("{data}{}", " ".repeat(MAX_PUBLIC)),
        ] {
            assert!(parse(envelope(bad.as_bytes()).to_string().as_bytes(), IP).is_err());
        }
    }

    #[test]
    fn rejects_shared_or_malformed_credentials_and_leaked_seeds() {
        let mut env = envelope(public().to_string().as_bytes());
        for bad in [
            code("Host", 6, 7),
            code("Friend", 4, 7),
            code("Friend", 6, 5),
            code("Friend", 6, 7) + ".",
            code("Friend", 6, 7) + "=",
            code("Friend", 6, 7).replacen("MC4", "AAA", 1),
        ] {
            env["friend"] = json!(bad);
            assert!(parse(env.to_string().as_bytes(), IP).is_err());
        }
        let mut data = public();
        data["host"] = json!(STANDARD.encode([4; 256]));
        assert!(parse(envelope(data.to_string().as_bytes()).to_string().as_bytes(), IP).is_err());
    }

    #[test]
    fn requires_same_guild_owner_permissions_and_same_two_channels() {
        let host = UserId::new();
        let guest = UserId::new();
        let id = GuildId::new();
        let mut g = json!({"guild":{"id":id,"owner_id":host},"permissions":Permissions::ADMINISTRATOR,
            "channels":[{"id":ChannelId::new(),"guild_id":id,"kind":"text"},
                        {"id":ChannelId::new(),"guild_id":id,"kind":"voice"}]});
        let owner = vec![serde_json::from_value(g.clone()).unwrap()];
        let check = |value: &serde_json::Value, user| {
            common(host, &owner, user, &[serde_json::from_value(value.clone()).unwrap()])
        };
        assert!(!check(&g, guest));
        g["permissions"] = json!(Permissions::default_member());
        assert!(check(&g, guest));
        assert!(!check(&g, host));
        for (path, replacement) in [
            ("/guild/owner_id", json!(guest)),
            ("/guild/id", json!(GuildId::new())),
            ("/channels/1/id", json!(ChannelId::new())),
            ("/channels/0/kind", json!("voice")),
            ("/channels/1/guild_id", json!(GuildId::new())),
        ] {
            let mut bad = g.clone();
            *bad.pointer_mut(path).unwrap() = replacement;
            assert!(!check(&bad, guest));
        }
    }
}

#[cfg(test)]
mod disk_tests {
    use super::*;

    #[test]
    fn publish_is_idempotent_but_never_replaces_a_different_file() {
        let dir = std::env::temp_dir().join(format!("vorkiri-handoff-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("fixture.json");
        let data = b"{\"public\":true}\n";
        publish(&path, data).unwrap();
        publish(&path, data).unwrap();
        assert!(publish(&path, b"other").is_err());
        assert!(publish(&path, &data[..data.len() - 1]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
