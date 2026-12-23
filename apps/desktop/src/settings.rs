//! Per-user settings kept between starts, in `%APPDATA%\Vorkiri\settings.json`
//! (or the platform's config dir).
//!
//! Only non-secret values live here; session tokens and the key for the local
//! message history are in the OS credential store (see `store`).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sivryn_client_core::protocol::media::{ContentHint, ScreenShareLimits};
use sivryn_client_core::protocol::{CategoryId, ChannelId, GuildId};
use sivryn_media::{AudioConfig, CameraQuality};

use crate::hotkeys::Keybind;
use crate::store::AccountId;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Instance URL of the last successful login.
    pub last_instance: Option<String>,
    /// Username of the last successful login.
    pub last_username: Option<String>,
    /// Account that signs in automatically (its token is in the credential store).
    pub auto_login: Option<AccountId>,
    pub last_guild: Option<GuildId>,
    /// The direct message opened last; the Vorkiri logo goes back to it.
    pub last_dm: Option<ChannelId>,
    pub audio: AudioConfig,
    /// Per-participant volume (identity, or `identity:screen` for share audio).
    #[serde(deserialize_with = "read_volumes")]
    pub volumes: HashMap<String, f32>,
    /// Presentation only: folding the mixer never changes a source gain.
    pub mixer_collapsed: bool,
    /// Participants muted for this user only.
    pub muted_users: std::collections::HashSet<String>,
    /// Member list on the right of guild channels.
    pub member_list: bool,
    /// Attach previews of the first link to messages you send.
    pub link_previews: bool,
    /// Folded channel categories.
    pub collapsed_categories: std::collections::HashSet<CategoryId>,
    /// Ask before leaving one voice channel for another.
    pub confirm_voice_switch: bool,
    /// Legacy preference only. Offline packages always require confirmation.
    pub auto_update: bool,
    /// Start with Windows (installed copies).
    pub autostart: bool,
    /// When started with Windows, only the notification area icon shows.
    pub start_minimized: bool,
    /// The close button hides the window to the notification area.
    pub close_to_tray: bool,
    /// Widths of the channel list and of a voice channel's chat, in pixels.
    pub sidebar_width: f64,
    pub voice_chat_width: f64,
    pub video: VideoSettings,
    pub keybinds: Keybinds,
    pub appearance: Appearance,
    pub notifications: Notifications,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            last_instance: None,
            last_username: None,
            auto_login: None,
            last_guild: None,
            last_dm: None,
            audio: AudioConfig::default(),
            volumes: HashMap::new(),
            mixer_collapsed: false,
            muted_users: Default::default(),
            member_list: true,
            link_previews: true,
            collapsed_categories: Default::default(),
            confirm_voice_switch: true,
            auto_update: false,
            autostart: true,
            start_minimized: true,
            close_to_tray: true,
            sidebar_width: 252.0,
            voice_chat_width: 380.0,
            video: VideoSettings::default(),
            keybinds: Keybinds::default(),
            appearance: Appearance::default(),
            notifications: Notifications::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    /// Camera name; `None` uses the first camera.
    pub camera: Option<String>,
    pub camera_quality: CameraQuality,
    /// Screen share resolution and frame rate (the last ones used).
    pub screen_resolution: ScreenResolution,
    pub screen_fps: u32,
    pub screen_hint: ContentHint,
    /// Share the shared window's (or the system's) sound along with the picture.
    pub screen_audio: bool,
    /// The share picker's last tab: windows (`true`) or screens.
    pub share_windows_tab: bool,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            camera: None,
            camera_quality: CameraQuality::default(),
            screen_resolution: ScreenResolution::default(),
            screen_fps: 60,
            screen_hint: ContentHint::Detail,
            screen_audio: true,
            share_windows_tab: false,
        }
    }
}

/// Screen share resolution; the server's limits still apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenResolution {
    P720,
    #[default]
    P1080,
    P1440,
    P2160,
}

/// Frame rates offered for screen sharing.
pub const SCREEN_FPS: [u32; 3] = [15, 30, 60];

impl ScreenResolution {
    pub const ALL: [ScreenResolution; 4] =
        [ScreenResolution::P720, ScreenResolution::P1080, ScreenResolution::P1440, ScreenResolution::P2160];

    pub fn label(self) -> &'static str {
        match self {
            ScreenResolution::P720 => "720p",
            ScreenResolution::P1080 => "1080p",
            ScreenResolution::P1440 => "1440p",
            ScreenResolution::P2160 => "4K",
        }
    }

    fn size(self) -> (u32, u32) {
        match self {
            ScreenResolution::P720 => (1280, 720),
            ScreenResolution::P1080 => (1920, 1080),
            ScreenResolution::P1440 => (2560, 1440),
            ScreenResolution::P2160 => (3840, 2160),
        }
    }
}

impl VideoSettings {
    /// The server's limits narrowed to the chosen resolution and frame rate.
    pub fn screen_limits(&self, server: &ScreenShareLimits) -> ScreenShareLimits {
        let (w, h) = self.screen_resolution.size();
        ScreenShareLimits {
            max_width: server.max_width.min(w),
            max_height: server.max_height.min(h),
            max_fps: server.max_fps.min(self.screen_fps.max(1)),
            ..server.clone()
        }
    }

    pub fn screen_label(&self) -> String {
        format!("{} · {} {}", self.screen_resolution.label(), self.screen_fps, crate::i18n::t("units.fps"))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keybinds {
    pub push_to_talk: Option<Keybind>,
    pub toggle_mute: Option<Keybind>,
    pub toggle_deafen: Option<Keybind>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    Dark,
    Light,
    #[default]
    System,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    System,
    German,
    English,
    #[default]
    Russian,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub theme: Theme,
    pub language: Language,
    /// Base font size in px (13–18).
    pub font_size: u8,
    /// Tighter message list without avatars on every line.
    pub compact: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self { theme: Theme::Dark, language: Language::default(), font_size: 15, compact: false }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notifications {
    /// Sound for messages in channels you're not looking at.
    pub message_sound: bool,
    pub presence: bool,
    /// Windows notifications for new messages.
    pub desktop: bool,
}

impl Default for Notifications {
    fn default() -> Self {
        Self { message_sound: true, desktop: true, presence: true }
    }
}

/// `%APPDATA%\Vorkiri` (or `$XDG_CONFIG_HOME/Vorkiri`, `~/.config/Vorkiri`).
pub fn config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join(storage_name()))
}

/// The selected trust pin separates histories even on re-use of the same IP.
pub fn storage_name() -> String {
    let id = sivryn_client_core::server_profile::id().unwrap_or("unconfigured");
    let mut name = format!("Vorkiri25-{id}");
    if let Some(local) = profile() {
        name.push('-');
        name.push_str(&local);
    }
    name
}

/// `VORKIRI_PROFILE` (development): a second client with its own settings and
/// accounts next to the usual one, e.g. to test with two users at once.
pub fn profile() -> Option<String> {
    std::env::var("VORKIRI_PROFILE").ok().filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

fn path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("settings.json"))
}

// Treat corrupt entries individually: dropping all settings would also lose
// the mute list. Local players have ephemeral keys and are not participants.
fn read_volumes<'de, D: serde::Deserializer<'de>>(input: D) -> Result<HashMap<String, f32>, D::Error> {
    let mut volumes = HashMap::new();
    if let serde_json::Value::Object(entries) = serde_json::Value::deserialize(input)? {
        for (key, value) in entries {
            if !key.starts_with(sivryn_media::audio::LOCAL_PREFIX)
                && let Some(number) = value.as_f64()
            {
                let gain = sivryn_media::audio::bounded_volume(&key, number as f32);
                volumes.insert(key, gain);
            }
        }
    }
    Ok(volumes)
}

impl Settings {
    /// Muting overrides playback, never the saved position of a slider.
    pub fn set_participant_volume(&mut self, key: &str, value: f32) {
        if !key.starts_with(sivryn_media::audio::LOCAL_PREFIX) {
            self.volumes.insert(key.to_owned(), sivryn_media::audio::bounded_volume(key, value));
        }
    }

    pub fn effective_volumes(&self) -> HashMap<String, f32> {
        let mut volumes = self.volumes.clone();
        for key in &self.muted_users {
            volumes.insert(key.clone(), 0.0);
        }
        volumes
    }

    /// Loads settings; missing or unreadable files give the defaults.
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = path() else { return };
        // Write to a temporary file first so a crash never leaves half a file.
        let tmp = path.with_extension("json.tmp");
        let result = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&tmp, serde_json::to_vec_pretty(self).expect("settings serialize")))
            .and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(e) = result {
            tracing::warn!(error = %e, path = %path.display(), "could not save settings");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn participant_volume_old_and_invalid_settings() {
        let old = r#"{"volumes":{"B":1.4,"B:screen":2.0},"muted_users":["B"],"last_username":"lab"}"#;
        let saved: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(saved.volumes["B"], 1.4);
        assert_eq!(saved.volumes["B:screen"], 2.0);
        assert!(saved.muted_users.contains("B"));
        let mixed = r#"{"volumes":{"B":77,"B:screen":3,"C":-1,"D":0.5,"player:lab":1},"muted_users":["B"]}"#;
        let saved: Settings = serde_json::from_str(mixed).unwrap();
        assert_eq!(saved.volumes["B"], 3.0);
        assert_eq!(saved.volumes["B:screen"], 2.0);
        assert_eq!(saved.volumes["C"], 0.0);
        assert_eq!(saved.volumes["D"], 0.5);
        assert!(!saved.volumes.contains_key("player:lab"));
        let broken = r#"{"volumes":{"B":null,"C":"bad","D":1.4},"muted_users":["B"],"last_username":"lab"}"#;
        let saved: Settings = serde_json::from_str(broken).unwrap();
        assert_eq!(saved.last_username.as_deref(), Some("lab"));
        assert_eq!(saved.volumes["D"], 1.4);
        assert!(saved.muted_users.contains("B"));
        assert_eq!(saved.volumes.get("C").copied().unwrap_or(1.0), 1.0);
    }

    #[test]
    fn night_mixer_persists_fold_without_changing_gain_or_mute() {
        let old: Settings =
            serde_json::from_str(r#"{"volumes":{"B":2.75,"B:screen":0.65},"muted_users":["B:screen"]}"#).unwrap();
        let mut data = serde_json::to_value(&old).unwrap();
        assert_eq!(data["mixer_collapsed"], false);
        data["mixer_collapsed"] = true.into();
        let folded: Settings = serde_json::from_value(data).unwrap();
        assert_eq!(serde_json::to_value(&folded).unwrap()["mixer_collapsed"], true);
        assert_eq!(folded.volumes, old.volumes);
        assert_eq!(folded.effective_volumes(), old.effective_volumes());
        assert_eq!(folded.effective_volumes()["B:screen"], 0.0);
    }

    #[test]
    fn old_settings_files_still_load() {
        let old = r#"{ "last_instance": "https://chat.example.com", "last_username": "rtb" }"#;
        let s: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(s.last_username.as_deref(), Some("rtb"));
        assert_eq!(s.audio, AudioConfig::default());
        assert_eq!(s.appearance.font_size, 15);
        assert_eq!(s.appearance.language, Language::Russian);
        assert!(s.video.screen_audio);
    }

    #[test]
    fn pilot_language_preferences() {
        assert_eq!(Settings::default().appearance.language, Language::Russian);
        let partial: Settings = serde_json::from_str(r#"{"appearance":{"compact":true}}"#).unwrap();
        assert_eq!(partial.appearance.language, Language::Russian);
        for (name, language) in [
            ("System", Language::System),
            ("German", Language::German),
            ("English", Language::English),
            ("Russian", Language::Russian),
        ] {
            let json = serde_json::json!({"appearance": {"language": name}});
            let settings: Settings = serde_json::from_value(json).unwrap();
            assert_eq!(settings.appearance.language, language);
            assert_eq!(serde_json::to_value(settings).unwrap()["appearance"]["language"], name);
        }
    }

    #[test]
    fn screen_quality_respects_server_limits() {
        let server = ScreenShareLimits::default(); // 1440p60
        let mut video =
            VideoSettings { screen_resolution: ScreenResolution::P2160, screen_fps: 30, ..Default::default() };
        let four_k = video.screen_limits(&server);
        assert_eq!((four_k.max_width, four_k.max_height, four_k.max_fps), (2560, 1440, 30));
        video.screen_resolution = ScreenResolution::P720;
        video.screen_fps = 15;
        let low = video.screen_limits(&server);
        assert_eq!((low.max_width, low.max_height, low.max_fps), (1280, 720, 15));
        assert_eq!(low.max_bitrate_bps, server.max_bitrate_bps);
        assert_eq!(video.screen_label(), format!("720p · 15 {}", crate::i18n::t("units.fps")));
    }
}
