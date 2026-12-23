//! One separate pilot invite per person. Never store the password in Settings.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sivryn_client_core::pilot;

use crate::i18n::t;

fn entry(role: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(&format!("{}.Pilot.1", crate::settings::storage_name()), role)
        .map_err(|_| t("pilot.storage").into())
}
fn decode(code: &str) -> Result<(&str, Vec<u8>, &str), String> {
    let mut parts = code.trim().split('.');
    let (Some("VK1"), Some(role @ ("Host" | "Friend")), Some(key), Some(password), None) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(t("pilot.bad_code").into());
    };
    if key.len() != 64 || password.len() != 36 || URL_SAFE_NO_PAD.decode(password).is_err() {
        return Err(t("pilot.bad_code").into());
    }
    let der = URL_SAFE_NO_PAD.decode(key).map_err(|_| t("pilot.bad_code"))?;
    Ok((role, der, password))
}
pub async fn activate(code: &str) -> Result<crate::session::Session, String> {
    let code = crate::handoff::pass_for(code, sivryn_client_core::server_profile::id()).map_err(str::to_owned)?;
    let (role, key, password) = decode(code)?;
    pilot::configure(role, key.clone()).map_err(|_| t("pilot.bad_code"))?;
    let session = crate::session::Session::login(pilot::endpoint(), role, password, false, None).await?;
    entry(role)?.set_secret(&key).map_err(|_| t("pilot.save_failed").to_string())?;
    Ok(session)
}
pub fn restore(username: Option<&str>) -> Result<(), String> {
    let role = username.ok_or_else(|| t("pilot.bad_code"))?;
    if guest_role(role) {
        return guest_config(&guest_pass(role)?);
    }
    let key = entry(role)?.get_secret().map_err(|_| t("pilot.bad_code"))?;
    pilot::configure(role, key).map_err(str::to_owned)
}

#[derive(Clone, PartialEq, serde::Deserialize)]
pub struct Panel {
    pub items: Vec<Managed>,
    pub code: Option<String>,
}
#[derive(Clone, PartialEq, serde::Deserialize)]
pub struct Managed {
    pub id: String,
    pub name: String,
    pub pending: bool,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Pass {
    username: String,
    password: String,
    cert: String,
    key: String,
}
fn guest_role(name: &str) -> bool {
    name.strip_prefix("g_").is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn valid_nick(n: &str) -> bool {
    !n.trim().is_empty() && n.chars().count() <= 32 && !n.chars().any(char::is_control)
}
fn vk2(text: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let bad = || t("pilot.bad_code").to_owned();
    let mut parts = text.trim().split('.');
    let (Some("VK2"), Some(key), Some(cert), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(bad());
    };
    if key.len() != 64 || !(240..=1600).contains(&cert.len()) {
        return Err(bad());
    }
    Ok((URL_SAFE_NO_PAD.decode(cert).map_err(|_| bad())?, URL_SAFE_NO_PAD.decode(key).map_err(|_| bad())?))
}
fn guest_config(pass: &Pass) -> Result<(), String> {
    let (leaf, key) = vk2(&format!("VK2.{}.{}", pass.key, pass.cert))?;
    if !guest_role(&pass.username) || pass.password.len() != 43 {
        return Err(t("pilot.bad_code").into());
    }
    pilot::configure_identity(leaf, key).map_err(str::to_owned)
}
fn guest_pass(role: &str) -> Result<Pass, String> {
    let data = entry(role)?.get_secret().map_err(|_| t("pilot.storage"))?;
    let pass: Pass = serde_json::from_slice(&data).map_err(|_| t("pilot.storage"))?;
    if role != pass.username {
        return Err(t("pilot.storage").to_owned());
    }
    Ok(pass)
}
pub fn saved_guest() -> Option<String> {
    crate::settings::Settings::load().last_username.filter(|x| guest_role(x) && guest_pass(x).is_ok())
}
pub async fn resume_guest(role: &str) -> Result<crate::session::Session, String> {
    let p = guest_pass(role)?;
    guest_config(&p)?;
    crate::session::Session::login(pilot::endpoint(), role, &p.password, false, None).await
}
pub async fn enroll(input: &str, nick: &str) -> Result<crate::session::Session, String> {
    let nick = nick.trim();
    if !valid_nick(nick) {
        return Err(t("pilot.bad_code").into());
    }
    let (leaf, key) = vk2(input)?;
    pilot::configure_identity(leaf, key).map_err(|_| t("pilot.bad_code"))?;
    let resp = pilot::membership_client()
        .map_err(|_| t("m11.fail"))?
        .post(format!("{}/vk/enroll", pilot::endpoint()))
        .json(&serde_json::json!({"nick":nick}))
        .send()
        .await
        .map_err(|_| t("m11.fail"))?;
    if !resp.status().is_success() {
        return Err(t(if resp.status().is_client_error() { "m11.expired" } else { "m11.fail" }).into());
    }
    let pass: Pass = resp.json().await.map_err(|_| t("m11.fail"))?;
    guest_config(&pass)?;
    let secret = serde_json::to_vec(&pass).map_err(|_| t("pilot.storage"))?;
    entry(&pass.username)?.set_secret(&secret).map_err(|_| t("pilot.save_failed"))?;
    let mut prefs = crate::settings::Settings::load();
    prefs.last_username = Some(pass.username.clone());
    prefs.save();
    resume_guest(&pass.username).await
}
pub async fn manage(
    s: &crate::session::Session,
    guild: sivryn_client_core::protocol::GuildId,
    action: &str,
    id: &str,
) -> Result<Panel, String> {
    if s.user.username != "Host" || !matches!(action, "list" | "create" | "cancel" | "revoke") {
        return Err(t("m11.fail").into());
    }
    pilot::membership_client()
        .map_err(|_| t("m11.fail"))?
        .post(format!("{}/vk/manage", pilot::endpoint()))
        .bearer_auth(s.api.token().ok_or_else(|| t("m11.fail"))?)
        .json(&serde_json::json!({"guild":guild,"action":action,"id":id}))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| t("m11.fail"))?
        .json()
        .await
        .map_err(|_| t("m11.fail").into())
}

#[test]
fn members11_reject_role_confusion() {
    assert!(vk2("VK1.Host.xxx.test").is_err());
    for input in ["VK2.", "VK2.foo.bar", "VK2.a.b.c", "VK2.Host.abc"] {
        assert!(vk2(input).is_err());
    }
    assert!(!guest_role("Host") && !guest_role("Friend") && !guest_role("g_../../"));
    assert!(guest_role("g_1234567890abcdef"));
    assert!(!valid_nick("\u{1}") && !valid_nick("  ") && !valid_nick(&"а".repeat(33)) && valid_nick("Сова 🦉"));
}
#[test]
fn rejects_malformed_invites() {
    for bad in ["", "VK1.Host.bad.no", "VK1.Other.missing.data", "https://example.invalid"] {
        assert!(decode(bad).is_err());
    }
}
/// Run one process per participant, each given its own private code file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires active pilot, two test processes, no hardware"]
async fn pilot_two_peers() {
    sivryn_client_core::server_profile::activate().unwrap();
    use sivryn_client_core::{
        ApiClient, connect_gateway,
        protocol::{gateway::ServerMessage, model::ChannelKind},
    };
    use sivryn_media::{AudioConfig, AudioEngine, CallEvent, VoiceCall};
    use tokio::time::{Duration, sleep, timeout};
    let input = std::fs::read_to_string(std::env::var_os("VK_CODE_FILE").expect("code file")).unwrap();
    let (role, key, password) = decode(&input).unwrap();
    assert!(pilot::configure(if role == "Host" { "Friend" } else { "Host" }, key.clone()).is_err());
    pilot::configure(role, key).unwrap();
    let mut api = ApiClient::new(pilot::endpoint()).unwrap();
    assert_eq!(api.instance_info().await.expect("private HTTPS").name, "Vorkiri");
    let user = api.login(role, password).await.expect("pilot login");
    assert_eq!(user.username, role);
    let mut gw = connect_gateway(&api, None).await.expect("pilot gateway");
    timeout(Duration::from_secs(10), async {
        loop {
            match gw.events.recv().await.expect("gateway closed") {
                ServerMessage::Ready { user: u, .. } => {
                    assert_eq!(u.id, user.id);
                    break;
                }
                ServerMessage::InvalidSession { .. } => panic!("invalid session"),
                _ => {}
            }
        }
    })
    .await
    .expect("Ready");
    eprintln!("{role} HTTPS LOGIN + GATEWAY READY");
    let guild = api.guilds().await.unwrap().remove(0);
    let voice = guild.channels.iter().find(|c| c.kind == ChannelKind::Voice).unwrap();
    let join = api.join_voice(voice.id).await.expect("join ticket");
    assert_eq!(join.livekit_url.trim_end_matches('/'), pilot::endpoint().replacen("https://", "wss://", 1));
    let engine = AudioEngine::new(AudioConfig::default());
    let result = timeout(Duration::from_secs(28), VoiceCall::join(&join, None, engine)).await.expect("timeout");
    let Ok((call, mut events)) = result else { panic!("RTC join failed") };
    assert_eq!(call.identity(), user.id.to_string());
    eprintln!("{role} ROOM_CONNECTED");
    let saw_peer = timeout(Duration::from_secs(20), async {
        while let Some(event) = events.recv().await {
            if let CallEvent::ParticipantJoined { identity, .. } = event {
                if identity != call.identity() {
                    return true;
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    sleep(Duration::from_secs(2)).await;
    call.leave().await;
    api.logout().await.unwrap();
    assert!(saw_peer);
    eprintln!("{role} PEER_SEEN + LEAVE_OK");
}
