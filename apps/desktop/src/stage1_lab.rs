//! Destructive to the disposable lab instance: start with an empty invite-only database.
//! A child of `store` so the test can open a real SQLite store without the OS keyring.

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};
use rusqlite::Connection;
use sivryn_client_core::protocol::api::{InstanceInfo, RegisterRequest, RegistrationMode};
use sivryn_client_core::protocol::model::{Attachment, ChannelKind, MessageContent, MessageKind, User};
use sivryn_client_core::protocol::{ChannelId, GuildId, MessageId};
use sivryn_client_core::{ApiClient, ClientError};

use super::{AccountId, Store};
use crate::messages::Record;
use crate::session::Session;
use crate::{chat, files};

const INSTANCE: &str = "http://127.0.0.1:18081";
fn lab_temp() -> PathBuf {
    let dir = PathBuf::from(std::env::var_os("VK_DISPOSABLE_TEMP").expect("set disposable test directory"));
    assert!(dir.is_absolute() && dir.parent().is_some());
    dir
}
const OPEN: &str = "http://127.0.0.1:18080";

/// Each login runs in a new copy of this test executable. The parent owns
/// the private profile; the disposable password travels only over stdin.
#[tokio::test(flavor = "current_thread")]
#[ignore = "requires Lab354-open via SSH and a disposable APPDATA"]
async fn participant_volume_relogin() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    assert!(std::env::var("SIVRYN_TEST_INSTANCE").as_deref() == Ok(OPEN));
    assert!(std::env::var("SIVRYN_PROFILE").as_deref() == Ok("LabTest"));
    assert!(std::env::temp_dir() == lab_temp());
    sivryn_client_core::install_crypto_provider();
    let mut api = check(ApiClient::new(OPEN), "volume client");
    let info = check(api.instance_info().await, "volume preflight");
    assert!(info.name == "Lab354-open" && info.registration == RegistrationMode::Open);
    if let Ok(phase) = std::env::var("SIVRYN_VOLUME_PHASE") {
        volume_phase(api, &phase).await;
        return;
    }

    let scratch = Scratch::new();
    let account = registration(&format!("va{}", &URL_SAFE_NO_PAD.encode(secret())[..16]), None);
    let owner = check(api.register(&account).await, "volume owner");
    let guild = check(api.create_guild("Audio", "Text", "Voice").await, "volume guild");
    let invite = check(api.create_invite(guild.guild.id).await, "volume invite");
    let mut other = check(ApiClient::new(OPEN), "volume peer");
    let peer = registration(&format!("vb{}", &URL_SAFE_NO_PAD.encode(secret())[..16]), Some(invite));
    let b = check(other.register(&peer).await, "volume peer registration");
    check(other.logout().await, "peer logout");
    check(api.logout().await, "volume initial logout");
    let payload = (account.username, account.password, owner.id, guild.guild.id, b.id);
    for phase in ["adjust", "unmute", "reset"] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "store::stage1_lab::participant_volume_relogin"])
            .env("APPDATA", &scratch.0)
            .env("SIVRYN_VOLUME_PHASE", phase)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(&serde_json::to_vec(&payload).unwrap()).unwrap();
        drop(pipe);
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "phase {phase}"
        );
        eprintln!("volume profile: {phase} ok");
    }
}

async fn volume_phase(mut api: ApiClient, phase: &str) {
    use crate::settings::{Settings, config_dir};
    use sivryn_client_core::protocol::UserId;

    let dir = config_dir().unwrap();
    assert!(dir.parent().unwrap().parent() == Some(lab_temp().as_path()));
    assert!(dir.parent().unwrap().file_name().unwrap().to_string_lossy().starts_with("stage1-"));
    let (name, password, owner, guild, peer): (String, String, UserId, GuildId, UserId) =
        check(serde_json::from_reader(std::io::stdin().lock()), "volume lab input");
    let me = check(api.login(&name, &password).await, "volume login");
    assert!(me.id == owner);
    assert!(check(api.members(guild).await, "membership").iter().any(|m| m.user.id == peer));
    let key = peer.to_string();
    let screen = sivryn_media::screen_volume_key(&key);
    let mut s = Settings::load();
    match phase {
        "adjust" => {
            assert!(s.volumes.is_empty());
            s.muted_users.insert(key.clone());
            s.muted_users.insert(screen.clone());
            for level in [0.0, 0.5, 1.0, 1.4, 2.0, 3.0] {
                s.set_participant_volume(&key, level);
                assert_eq!(s.volumes[&key], level);
                assert_eq!(s.effective_volumes()[&key], 0.0);
            }
            s.set_participant_volume(&screen, 3.0);
            assert_eq!(s.effective_volumes()[&screen], 0.0);
        }
        "unmute" => {
            assert_eq!(s.volumes[&key], 3.0);
            assert_eq!(s.volumes[&screen], 2.0);
            assert_eq!(s.effective_volumes()[&key], 0.0);
            assert!(s.muted_users.remove(&key));
            assert_eq!(s.effective_volumes()[&key], 3.0);
            assert_eq!(s.effective_volumes()[&screen], 0.0);
            s.set_participant_volume(&key, 1.0);
        }
        "reset" => {
            assert_eq!(s.effective_volumes()[&key], 1.0);
            assert_eq!(s.effective_volumes()[&screen], 0.0);
            assert!(s.muted_users.remove(&screen));
            assert_eq!(s.effective_volumes()[&screen], 2.0);
        }
        _ => panic!("unknown volume phase"),
    }
    s.save();
    assert!(Settings::load() == s);
    check(api.logout().await, "volume logout");
}

// Exercise each client path independently: a REST failure must not mask
// what the gateway does when the process inherits proxy variables.
#[tokio::test(flavor = "current_thread")]
#[ignore = "use tests/lab/route_probe.py on isolated Lab354-open only"]
async fn route_observation() {
    assert!(std::env::var("SIVRYN_TEST_INSTANCE").as_deref() == Ok(OPEN));
    assert!(std::env::var("SIVRYN_PROFILE").as_deref() == Ok("LabTest"));
    assert!(std::env::var("SIVRYN_ROUTE_PROBE").as_deref() == Ok("loopback"));
    sivryn_client_core::install_crypto_provider();
    check(tokio::time::timeout(Duration::from_secs(50), Box::pin(observe())).await, "route timeout");
}

async fn observe() {
    use sivryn_client_core::connect_gateway;
    use sivryn_client_core::protocol::api::{GuildWithChannels, SessionResponse, UploadedFile};
    use sivryn_client_core::protocol::gateway::ServerMessage;

    async fn fixture<T: serde::de::DeserializeOwned>(req: reqwest::RequestBuilder) -> T {
        let response = check(req.send().await, "fixture request");
        assert!(response.status().is_success(), "fixture rejected");
        check(response.json::<T>().await, "fixture body")
    }

    fn outcome<T>(result: Result<T, ClientError>, valid: impl FnOnce(T) -> bool) -> &'static str {
        match result {
            Ok(value) => {
                assert!(valid(value), "response mismatch");
                "ok"
            }
            Err(ClientError::Network(_)) => "network",
            _ => panic!("unexpected response"),
        }
    }

    // Seed a valid account and a ciphertext through the fixed SSH fixture
    // only. Never pass credentials between processes or persist them.
    let http = check(reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build(), "HTTP");
    let root = format!("{OPEN}/api/v1");
    let info: InstanceInfo = fixture(http.get(format!("{root}/instance"))).await;
    assert!(info.name == "Lab354-open" && info.registration == RegistrationMode::Open);
    let name = format!("rt{}", &URL_SAFE_NO_PAD.encode(secret())[..16]);
    let auth: SessionResponse =
        fixture(http.post(format!("{root}/auth/register")).json(&registration(&name, None))).await;
    let post = |path: &str| http.post(format!("{root}/{path}")).bearer_auth(&auth.token);
    let guild: GuildWithChannels = fixture(post("guilds").json(&serde_json::json!({"name":"Route"}))).await;
    let channel = guild.channels.iter().find(|c| c.kind == ChannelKind::Text).expect("text channel").id;
    let (_, bytes) = files::encrypt(&secret());
    let seed: UploadedFile = fixture(
        post(&format!("channels/{channel}/attachments"))
            .header("content-type", "application/octet-stream")
            .body(bytes.clone()),
    )
    .await;
    let api = check(ApiClient::new(OPEN), "client").with_token(auth.token);
    let rest = outcome(api.instance_info().await, |i| i.name == info.name);
    let upload = outcome(api.upload_attachment(channel, bytes.clone()).await, |f| f.size == seed.size);
    let download = outcome(api.download_file(seed.id).await, |b| b == bytes);
    let ws = match connect_gateway(&api, None).await {
        Ok(mut gw) => loop {
            match gw.events.recv().await.expect("gateway closed") {
                ServerMessage::Ready { user, .. } => {
                    assert!(user.id == auth.user.id);
                    break "ready";
                }
                ServerMessage::InvalidSession { .. } => panic!("session rejected"),
                _ => {}
            }
        },
        Err(_) => "failed",
    };
    eprintln!("ROUTE rest={rest} upload={upload} download={download} ws={ws}");
}

// A fresh pair of accounts per run. Do not fetch a message page: the gateway
// is the only way the other device can learn and decrypt the random text.
#[tokio::test(flavor = "current_thread")]
#[ignore = "requires the isolated Lab354-open via SSH"]
async fn realtime_both_ways() {
    assert!(std::env::var("SIVRYN_TEST_INSTANCE").as_deref() == Ok(OPEN));
    assert!(std::env::var("SIVRYN_PROFILE").as_deref() == Ok("LabTest"));
    sivryn_client_core::install_crypto_provider();
    check(tokio::time::timeout(Duration::from_secs(60), Box::pin(realtime())).await, "gateway timeout");
}

async fn realtime() {
    use sivryn_client_core::protocol::gateway::{Event, ServerMessage};
    use sivryn_client_core::{GatewayConnection, connect_gateway};

    async fn participant() -> Session {
        let mut api = check(ApiClient::new(OPEN), "open client");
        let name = format!("gw{}", &URL_SAFE_NO_PAD.encode(secret())[..16]);
        let user = check(api.register(&registration(&name, None)).await, "open registration");
        let store = Store::in_memory(AccountId { instance: OPEN.into(), user_id: user.id });
        check(Session::with_device(api, user, store).await, "gateway device")
    }

    async fn ready(s: &Session, guild: GuildId) -> GatewayConnection {
        let mut ws = check(connect_gateway(&s.api, Some(s.device_id)).await, "connect gateway");
        let mut hello = false;
        let mut identified = false;
        let mut heartbeat = false;
        while !(hello && identified && heartbeat) {
            match ws.events.recv().await.expect("gateway closed before ready") {
                ServerMessage::Hello { heartbeat_interval_ms, .. } => hello = heartbeat_interval_ms > 0,
                ServerMessage::Ready { user, guilds } => {
                    assert!(user.id == s.user.id && guilds.iter().any(|g| g.id == guild));
                    identified = true;
                }
                ServerMessage::HeartbeatAck { seq } => heartbeat = seq > 0,
                ServerMessage::InvalidSession { .. } => panic!("session rejected"),
                _ => {}
            }
        }
        ws
    }

    async fn deliver(from: &Session, to: &Session, ws: &mut GatewayConnection, channel: ChannelId) {
        let content = MessageContent { body: format!("Эфир {}", MessageId::new()), ..Default::default() };
        let sent = check(chat::send(from, channel, content, MessageKind::Message, None).await, "live send");
        receive_live(to, ws, channel, sent).await;
    }

    async fn receive_live(to: &Session, ws: &mut GatewayConnection, channel: ChannelId, sent: Record) {
        while let Some(frame) = ws.events.recv().await {
            if let ServerMessage::Event(Event::MessageCreate { message }) = frame
                && message.id == sent.id
            {
                assert!(message.channel_id == channel && !message.ciphertext.is_empty());
                assert!(chat::receive(to, channel, &[message]) == [sent], "wrong live message");
                return;
            }
        }
        panic!("gateway closed before delivery");
    }

    let http = check(reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build(), "HTTP");
    let info = check(http.get(format!("{OPEN}/api/v1/instance")).send().await, "preflight");
    let info = check(info.json::<InstanceInfo>().await, "open instance info");
    assert!(info.name == "Lab354-open" && info.registration == RegistrationMode::Open);
    let a = participant().await;
    let b = participant().await;
    let g = check(a.api.create_guild("Gateway", "Text", "Voice").await, "gateway guild");
    let channel = g.channels.iter().find(|c| c.kind == ChannelKind::Text).expect("text channel").id;
    a.history_channels.borrow_mut().insert(channel);
    assert!(check(chat::ensure_group(&a, channel).await, "gateway group"));
    let code = check(a.api.create_invite(g.guild.id).await, "gateway invite");
    check(b.api.accept_invite(&code).await, "gateway accept");
    join(&a, &b, g.guild.id, channel).await;
    let mut wa = ready(&a, g.guild.id).await;
    let mut wb = ready(&b, g.guild.id).await;
    deliver(&a, &b, &mut wb, channel).await;
    deliver(&b, &a, &mut wa, channel).await;
    let (image, png) = send_png(&a, channel).await;
    let id = image.id;
    receive_live(&b, &mut wb, channel, image).await;
    let rows = chat::history(&b, channel);
    let row = rows.iter().find(|r| r.id == id).expect("missing live image");
    let attachment = row.content.as_ref().and_then(|c| c.attachments.first()).expect("missing file");
    let bytes = check(b.api.download_file(attachment.file_id).await, "download as B");
    verify_png(attachment, &bytes, &png);
    drop(wb);
    let mut wb = ready(&b, g.guild.id).await;
    deliver(&a, &b, &mut wb, channel).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires an empty invite-only SIVRYN_LAB_INSTANCE on loopback"]
async fn invite_history_restart() {
    assert!(
        std::env::var("SIVRYN_LAB_INSTANCE").as_deref() == Ok(INSTANCE),
        "SIVRYN_LAB_INSTANCE must be http://127.0.0.1:18081"
    );
    assert!(std::env::var("SIVRYN_PROFILE").as_deref() == Ok("LabTest"), "requires SIVRYN_PROFILE=LabTest");
    assert!(std::env::temp_dir() == lab_temp(), "source the lab environment first");
    sivryn_client_core::install_crypto_provider();
    check(tokio::time::timeout(Duration::from_secs(120), Box::pin(scenario())).await, "lab timeout");
}

// Neither server errors nor Debug dumps of records/credentials belong in test output.
#[track_caller]
fn check<T, E>(result: Result<T, E>, step: &'static str) -> T {
    result.unwrap_or_else(|_| panic!("{step}"))
}

fn secret() -> [u8; 32] {
    let mut bytes = [0; 32];
    check(getrandom::fill(&mut bytes), "OS randomness");
    bytes
}

fn registration(name: &str, invite_code: Option<String>) -> RegisterRequest {
    RegisterRequest { username: name.into(), password: URL_SAFE_NO_PAD.encode(secret()), invite_code }
}

fn client() -> ApiClient {
    check(ApiClient::new(INSTANCE), "create client")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = lab_temp().join(format!("stage1-{}", MessageId::new()));
        check(fs::create_dir(&path), "create private lab directory");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if fs::remove_dir_all(&self.0).is_err() && !std::thread::panicking() {
            panic!("lab directory cleanup failed");
        }
    }
}

async fn session(api: ApiClient, user: User, disk: Option<(&Scratch, &[u8; 32])>) -> Session {
    let (db, key) = match disk {
        Some((scratch, key)) => (Connection::open(scratch.0.join("b.db")), *key),
        None => (Connection::open_in_memory(), secret()),
    };
    let account = AccountId { instance: INSTANCE.into(), user_id: user.id };
    let cipher = XChaCha20Poly1305::new(&key.into());
    let store = check(Store::with_connection(check(db, "open SQLite"), cipher, account), "initialize store");
    check(Session::with_device(api, user, store).await, "load or register MLS device")
}

// The desktop API has no wrapper for the admin-only, one-use instance invite.
async fn instance_invite(http: &reqwest::Client, a: &Session) -> String {
    #[derive(serde::Deserialize)]
    struct Invite {
        code: String,
    }
    let req = http.post(format!("{INSTANCE}/api/v1/instance/invites")).bearer_auth(a.api.token().expect("A token"));
    let response = check(req.send().await, "request instance invite");
    assert!(response.status().is_success(), "A lacks instance admin rights");
    check(response.json::<Invite>().await, "decode instance invite").code
}

async fn join(a: &Session, member: &Session, guild: GuildId, channel: ChannelId) {
    let guilds = check(member.api.guilds().await, "list memberships");
    let joined = guilds.iter().find(|g| g.guild.id == guild).expect("missing invited guild");
    assert!(joined.guild.share_history && joined.channels.iter().any(|c| c.id == channel), "history not shared");
    member.history_channels.borrow_mut().insert(channel);
    check(chat::sync_members(a, channel).await, "sync members");
    let welcomes = check(chat::accept_welcomes(member).await, "accept MLS welcome");
    assert!(welcomes == [channel], "missing or unexpected welcome");
}

async fn send_png(a: &Session, channel: ChannelId) -> (Record, Vec<u8>) {
    let mut png = Vec::new();
    let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([36, 98, 180, 255]));
    check(image.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png), "encode PNG");
    let file = files::prepare("lab.png".into(), png.clone());
    assert!(file.mime == "image/png" && file.width == Some(2) && file.height == Some(2), "PNG metadata");
    // Use the uncached upload/download primitives: files::upload seeds a process-wide
    // plaintext cache and writes to LOCALAPPDATA, which would mask a broken receiver.
    let (key, sealed) = files::encrypt(&file.bytes);
    let uploaded = check(a.api.upload_attachment(channel, sealed).await, "upload encrypted PNG");
    let attachment = Attachment {
        file_id: uploaded.id,
        key,
        mime: file.mime,
        name: file.name,
        size: png.len() as u64,
        width: file.width,
        height: file.height,
        thumbnail: file.thumbnail,
        duration_ms: file.duration_ms,
    };
    let content = MessageContent { attachments: vec![attachment], ..Default::default() };
    let record = check(chat::send(a, channel, content, MessageKind::Message, None).await, "send PNG message");
    (record, png)
}

fn read_history(s: &Session, channel: ChannelId, expected: &[Record; 2]) -> Attachment {
    let rows = chat::history(s, channel);
    assert!(rows.len() == 2 && expected.iter().all(|r| rows.contains(r)), "stored text or attachment mismatch");
    let row = rows.iter().find(|r| r.id == expected[1].id).expect("PNG message missing");
    row.content.as_ref().and_then(|c| c.attachments.first()).expect("missing attachment").clone()
}

fn verify_png(attachment: &Attachment, sealed: &[u8], png: &[u8]) {
    assert!(sealed != png, "plaintext attachment");
    let plain = check(files::decrypt(&attachment.key, sealed), "decrypt received PNG");
    assert!(plain == png, "PNG bytes differ");
}

async fn scenario() {
    let http =
        check(reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build(), "lab HTTP");
    let info = check(http.get(format!("{INSTANCE}/api/v1/instance")).send().await, "lab preflight");
    assert!(info.status().is_success(), "unexpected lab response or redirect");
    let info = check(info.json::<InstanceInfo>().await, "instance info");
    assert!(info.registration == RegistrationMode::InviteOnly, "requires invite_only");

    let scratch = Scratch::new();
    let mut api = client();
    let owner = check(api.register(&registration("lab_owner", None)).await, "A bootstrap: requires empty instance");
    let a = session(api, owner, None).await;
    let g = check(a.api.create_guild("Lab", "Text", "Voice").await, "A create guild");
    assert!(g.guild.owner_id == a.user.id && g.guild.share_history, "owner or history policy");
    let channel = g.channels.iter().find(|c| c.kind == ChannelKind::Text).expect("missing text channel").id;
    a.history_channels.borrow_mut().insert(channel);
    assert!(check(chat::ensure_group(&a, channel).await, "A create group"), "A missing group");

    let mut api = client();
    let mut req = registration("lab_b", None);
    assert!(
        matches!(api.register(&req).await, Err(ClientError::Api { status, code, .. })
        if status == reqwest::StatusCode::FORBIDDEN && code == "invite_required"),
        "expected B invite_required"
    );
    assert!(api.token().is_none(), "rejected B obtained a token");
    req.invite_code = Some(instance_invite(&http, &a).await);
    let user = check(api.register(&req).await, "B register by instance invite");
    let key = secret();
    let b = session(api, user, Some((&scratch, &key))).await;
    let code = check(a.api.create_invite(g.guild.id).await, "invite B to guild");
    check(b.api.accept_invite(&code).await, "B accept guild invite");
    join(&a, &b, g.guild.id, channel).await;

    let text = MessageContent { body: format!("Привет {}", MessageId::new()), ..Default::default() };
    let text = check(chat::send(&a, channel, text, MessageKind::Message, None).await, "send text");
    let (image, png) = send_png(&a, channel).await;
    let expected = [text, image];
    let page = check(b.api.messages(channel, &Default::default()).await, "B encrypted page");
    for record in &expected {
        let wire = page.iter().find(|m| m.id == record.id).expect("message missing on server");
        assert!(
            !wire.ciphertext.is_empty() && wire.history.as_ref().is_some_and(|h| !h.is_empty()),
            "missing ciphertext"
        );
    }
    check(chat::catch_up(&b, channel).await, "B catch up");
    let cached = scratch.0.join("b.sealed");
    {
        let file = read_history(&b, channel, &expected);
        let bytes = check(b.api.download_file(file.file_id).await, "B download");
        verify_png(&file, &bytes, &png);
        check(fs::write(&cached, bytes), "save B ciphertext");
    }
    let device = b.device_id;
    let account = b.account();
    check(b.api.logout().await, "B API logout");
    drop(b);

    // Fresh token and connection; no catch_up or file download before reading local history.
    let mut api = client();
    let user = check(api.login(&req.username, &req.password).await, "B sign in again");
    assert!(user.id == account.user_id, "B account changed");
    let b = session(api, user, Some((&scratch, &key))).await;
    assert!(b.device_id == device && b.mls.borrow().has_group(channel), "B lost MLS device or group");
    let file = read_history(&b, channel, &expected);
    verify_png(&file, &check(fs::read(cached), "read B ciphertext"), &png);
    drop(b);

    // C did not exist when the messages were sent. Registration with a guild
    // invite joins the guild automatically; only A's MLS handoff supplies keys.
    let code = check(a.api.create_invite(g.guild.id).await, "invite C");
    let mut api = client();
    let user = check(api.register(&registration("lab_c", Some(code))).await, "C register by guild invite");
    let c = session(api, user, None).await;
    join(&a, &c, g.guild.id, channel).await;
    assert!(chat::history(&c, channel).is_empty(), "C store not empty");
    check(chat::catch_up(&c, channel).await, "C catch up");
    assert!(!check(c.store.history_keys(channel), "C history keys").is_empty(), "missing shared history keys");
    let file = read_history(&c, channel, &expected);
    let bytes = check(c.api.download_file(file.file_id).await, "C download");
    verify_png(&file, &bytes, &png);
}
