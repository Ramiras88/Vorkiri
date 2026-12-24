//! Full-screen settings with a section list on the left.

use dioxus_native::prelude::dioxus_core::spawn_forever;
use dioxus_native::prelude::*;
use sivryn_client_core::protocol::media::{ContentHint, VideoCodec};
use sivryn_media::audio::{input_devices, output_devices};
use sivryn_media::codec::HardwareEncoders;
use sivryn_media::{CameraQuality, NoiseSuppression, VoiceMode, list_cameras, media_foundation_available};

use super::guild_settings::GuildIcon;
use super::icons::{Icon, Svg};
use super::widgets::{Avatar, IconButton, RemoteImage, Segmented, Select, SelectOption, Slider, Toggle, opt};
use super::{AppState, CapturedKey, Services, SettingsPage};
use crate::hotkeys::Keybind;
use crate::i18n::t;
use crate::settings::{Keybinds, Language, SCREEN_FPS, ScreenResolution, Theme};
use sivryn_client_core::protocol::GuildId;
use sivryn_client_core::protocol::api::UpdateMeRequest;

const PAGES: [(SettingsPage, Icon, &str); 10] = [
    (SettingsPage::Account, Icon::User, "settings.account"),
    (SettingsPage::Privacy, Icon::Lock, "settings.privacy"),
    (SettingsPage::Network, Icon::Link, "settings.network"),
    (SettingsPage::Voice, Icon::Mic, "settings.voice"),
    (SettingsPage::Video, Icon::Video, "settings.video"),
    (SettingsPage::Keybinds, Icon::Keyboard, "settings.keybinds"),
    (SettingsPage::Appearance, Icon::Palette, "settings.appearance"),
    (SettingsPage::Notifications, Icon::Bell, "settings.notifications"),
    (SettingsPage::Windows, Icon::Monitor, "settings.windows"),
    (SettingsPage::About, Icon::Info, "settings.about"),
];

#[test]
fn network18d_reachable_from_settings() {
    assert_eq!(PAGES.iter().filter(|(_, _, key)| *key == "settings.network").count(), 1);
}

#[component]
pub fn SettingsView() -> Element {
    let mut state = use_context::<AppState>();
    let Some(page) = *state.settings_page.read() else { return rsx! {} };

    rsx! {
        div { class: "settings",
            onclick:move |_| if state.device_menu.peek().is_some() {state.device_menu.set(None);},
            onkeydown: move |e| {
                if e.key() == Key::Escape {
                    super::close_topmost(state);
                }
            },
            nav { class: "settings-nav",
                div { class: "settings-nav-title", {t("settings.title")} }
                for (p, icon, key) in PAGES {
                    div {
                        key: "{key}",
                        class: if p == page || matches!((p,page),(SettingsPage::About,SettingsPage::Credits)) { "nav-item active" } else { "nav-item" },
                        onclick: move |_| state.settings_page.set(Some(p)),
                        Svg { icon, size: 18 }
                        span { {t(key)} }
                    }
                }
            }
            // One scroll position per page: keyed, so switching pages starts at the top.
            if page == SettingsPage::Network { super::network::NetworkPane {} }
            for p in [page].into_iter().filter(|p| *p!=SettingsPage::Network) {
                div { key: "{p:?}", class: "settings-body",
                    div { class: "settings-content",
                        match page {
                            SettingsPage::Account => rsx! { AccountPage {} },
                            SettingsPage::Network => unreachable!("network owns its scroll container"),
                            SettingsPage::Privacy => rsx! { PrivacyPage {} },
                            SettingsPage::Voice => rsx! { VoicePage {} },
                            SettingsPage::Video => rsx! { VideoPage {} },
                            SettingsPage::Keybinds => rsx! { KeybindsPage {} },
                            SettingsPage::Appearance => rsx! { AppearancePage {} },
                            SettingsPage::Notifications => rsx! { NotificationsPage {} },
                            SettingsPage::Windows => rsx! { WindowsPage {} },
                            SettingsPage::About => rsx! { AboutPage {} },
                            SettingsPage::Credits => rsx! { CreditsPage {} },
                        }
                    }
                    div { class: "settings-close",
                        IconButton { icon: Icon::X, class: "outlined", onclick: move |_| state.settings_page.set(None) }
                        span { "ESC" }
                    }
                }
            }
        }
    }
}

#[component]
fn Field(label: String, #[props(default)] hint: Option<String>, children: Element) -> Element {
    rsx! {
        div { class: "field",
            div { class: "field-label", "{label}" }
            {children}
            if let Some(hint) = hint {
                div { class: "hint", "{hint}" }
            }
        }
    }
}

#[component]
pub(super) fn ToggleRow(
    label: String,
    #[props(default)] hint: Option<String>,
    on: bool,
    onchange: EventHandler<bool>,
) -> Element {
    rsx! {
        div { class: "toggle-row",
            div {
                div { class: "toggle-label", "{label}" }
                if let Some(hint) = hint {
                    div { class: "hint", "{hint}" }
                }
            }
            Toggle { on, onchange }
        }
    }
}

#[component]
pub(super) fn ProfileButton() -> Element {
    let mut state = use_context::<AppState>();
    let id = state.me();
    let name = id.map(|id| state.username(id)).unwrap_or_default();
    rsx! {
        button { class: "night-btn my-profile", title: t("profile.edit"),
            onclick: move |_| state.settings_page.set(Some(SettingsPage::Account)),
            Avatar { name, id, size: 26 }
            {t("profile.short")}
        }
    }
}

fn nickname_patch(text: &str) -> UpdateMeRequest {
    let text = text.trim();
    UpdateMeRequest { display_name: Some((!text.is_empty()).then(|| text.to_owned())), ..Default::default() }
}

#[component]
fn ProfileEditor(
    id: sivryn_client_core::protocol::UserId,
    username: String,
    banner: Option<sivryn_client_core::protocol::FileId>,
    bio: String,
) -> Element {
    let mut state = use_context::<AppState>();
    let current = state.username(id);
    // The session contains the login snapshot. Follow the live name until the user starts typing.
    let mut draft = use_signal(|| None::<String>);
    let text = draft.read().clone().unwrap_or_else(|| if current == username { String::new() } else { current });
    let preview = if text.trim().is_empty() { username.clone() } else { text.trim().to_owned() };
    let mut saving = use_signal(|| false);
    let mut removing = use_signal(|| false);
    let mut save = move || {
        if *saving.peek() {
            return;
        }
        let Some(s) = state.session.cloned().filter(|s| s.user.id == id) else { return };
        let Some(value) = draft.peek().clone() else { return };
        let req = nickname_patch(&value);
        saving.set(true);
        spawn_forever(async move {
            let result = s.api.update_me(&req).await;
            super::widgets::set_if_alive(saving, false);
            if state.me() != Some(id) {
                return;
            }
            match result {
                Ok(_) => {
                    let saved = req.display_name.flatten().unwrap_or(s.user.username);
                    state.users.write().insert(id, saved);
                    if let Ok(mut edit) = draft.try_write() {
                        if edit.as_deref() == Some(value.as_str()) {
                            *edit = None;
                        }
                    }
                    state.toast(t("profile.saved"), false);
                }
                Err(e) => state.report(Err(e.to_string())),
            }
        });
    };
    let pick = move |_| {
        if !*removing.peek() {
            super::crop::pick(state, super::crop::CropPurpose::Avatar);
        }
    };
    let remove = move |_| {
        if *removing.peek() {
            return;
        }
        let Some(s) = state.session.cloned().filter(|s| s.user.id == id) else { return };
        removing.set(true);
        spawn_forever(async move {
            let result = s.api.remove_profile_image(false).await;
            super::widgets::set_if_alive(removing, false);
            if state.me() != Some(id) {
                return;
            }
            match result {
                Ok(()) => {
                    state.avatars.write().remove(&id);
                    state.toast(t("profile.avatar_saved"), false);
                }
                Err(e) => state.report(Err(e.to_string())),
            }
        });
    };
    rsx! {
        div { class: "profile-editor",
            div { class: "profile-preview",
                div { class: "profile-banner",
                    for file in banner.iter() {
                        RemoteImage { key: "{file}", file: *file, size: 800, animate: true, cover: true }
                    }
                }
                div { class: "profile-preview-body",
                    button { class: "profile-avatar", title: t("profile.change_avatar"), disabled:*state.picking_image.read() || *removing.read(), onclick: pick,
                        Avatar { name: preview.clone(), id: Some(id), size: 68 }
                    }
                    div { class: "account-name", "{preview}" }
                    div { class: "muted", "@{username}" }
                }
            }
            div { class: "row wrap",
                button { class: "button small change-avatar", disabled:*state.picking_image.read() || *removing.read(), onclick: pick, {t("profile.change_avatar")} }
                if state.avatars.read().contains_key(&id) {
                    button { class: "button small ghost remove-avatar", disabled:*state.picking_image.read() || *removing.read(), onclick: remove, {t("profile.remove_avatar")} }
                }
            }
            Field { label: t("profile.display_name").to_string(), hint: t("profile.display_name_hint").to_string(),
                div { class: "row nickname-row",
                    input { class: "input", value: "{text}", placeholder: "{username}", maxlength: "32",
                        oninput: move |e| draft.set(Some(e.value())),
                        onkeydown: move |e| if e.key() == Key::Enter { save(); },
                    }
                    button { class: if *saving.read() || draft.read().is_none() { "button primary busy" } else { "button primary" },
                        onclick: move |_| save(), {t("profile.save_name")}
                    }
                }
            }
            if !bio.trim().is_empty() { div { class: "profile-bio small", "{bio}" } }
        }
    }
}

#[component]
fn AccountPage() -> Element {
    let state = use_context::<AppState>();
    let session = state.session.read();
    let Some(s) = session.as_ref() else { return rsx! {} };
    let (username, id, instance, device) =
        (s.user.username.clone(), s.user.id, s.api.base_url().to_owned(), s.device_id);
    drop(session);
    let name = state.username(id);
    let mut bio = use_signal(String::new);
    let mut banner = use_signal(|| None::<sivryn_client_core::protocol::FileId>);
    let mut loaded = use_signal(|| false);
    let mut busy = use_signal(|| false);
    // Description and banner come with the account settings; a new banner
    // (from the crop dialog) loads it again.
    let mut first_load = use_signal(|| true);
    use_effect(move || {
        let _ = state.profile_rev.read();
        let Some(s) = state.session.cloned() else { return };
        let first = *first_load.peek();

        spawn(async move {
            if let Ok(me) = s.api.me_settings().await {
                if first {
                    bio.set(me.bio);
                    first_load.set(false);
                }
                banner.set(me.banner_id);
                loaded.set(true);
            }
        });
    });

    let save = move |_| {
        let Some(s) = state.session.cloned() else { return };
        if *busy.peek() || !*loaded.peek() {
            return;
        }
        busy.set(true);
        let req = UpdateMeRequest { bio: Some(bio.peek().trim().to_owned()), ..Default::default() };
        spawn(async move {
            let result = s.api.update_me(&req).await;
            busy.set(false);
            match result {
                Ok(_) => state.toast(t("profile.saved"), false),
                Err(e) => state.report(Err(e.to_string())),
            }
        });
    };
    let remove_banner = move |_| {
        let Some(s) = state.session.cloned() else { return };
        spawn_forever(async move {
            match s.api.remove_profile_image(true).await {
                Ok(()) => super::widgets::set_if_alive(banner, None),
                Err(e) => state.report(Err(e.to_string())),
            }
        });
    };
    let current_banner = *banner.read();
    let has_guilds = !state.guilds.read().is_empty();
    rsx! {
        h1 { class: "section-title", {t("settings.account")} }
        ProfileEditor { id, username: username.clone(), banner: current_banner, bio: bio.read().clone() }
        div { class: "row wrap", style: "margin-bottom: 18px;",
            button { class: "button small", disabled:*state.picking_image.read(), onclick: move |_| super::crop::pick(state, super::crop::CropPurpose::Banner), {t("profile.change_banner")} }
            if current_banner.is_some() {
                button { class: "button small ghost", onclick: remove_banner, {t("profile.remove_banner")} }
            }
        }
        Field { label: t("profile.about").to_string(), hint: t("profile.about_hint").to_string(),
            textarea {
                class: "input textarea",
                value: "{bio}",
                maxlength: "190",
                oninput: move |e| bio.set(e.value()),
            }
        }
        div { class: "row",
            button { class: if *busy.read() || !*loaded.read() { "button primary busy" } else { "button primary" }, onclick: save, {t("common.save")} }
        }
        Field { label: t("profile.account_name").to_string(), hint: t("profile.account_name_hint").to_string(),
            div { class: "readonly-field", "@{username}" }
        }
        if has_guilds {
            div { class: "divider" }
            h2 { class: "subsection", {t("profile.server_names")} }
            p { class: "muted small lead-tight", {t("profile.server_names_hint")} }
            ServerNames { placeholder: name.clone() }
        }
        div { class: "divider" }
        div { class: "info-grid",
            div { class: "info-label", {t("settings.instance")} }
            div { "{instance}" }
            div { class: "info-label", {t("settings.device")} }
            div { class: "mono", "{device}" }
        }
        div { class: "callout",
            Svg { icon: Icon::ShieldCheck, size: 18 }
            span { {t("settings.device_hint")} }
        }
        button {
            class: "button danger",
            onclick: move |_| {
                spawn_forever(state.sign_out(true));
            },
            Svg { icon: Icon::LogOut, size: 16 }
            {t("settings.logout")}
        }
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;
    use sivryn_client_core::protocol::UserId;

    #[test]
    fn audio9_shortcuts_and_device_preferences() {
        let mut p = crate::settings::Settings::default();
        p.audio.input_device = Some("usb-in".into());
        p.audio.output_device = Some("usb-out".into());
        p.audio.noise_suppression = NoiseSuppression::RnNoise;
        p.audio.auto_sensitivity = false;
        p.audio.sensitivity_db = -37.;
        let k = Some(Keybind { vk: 0x78 });
        p.keybinds.push_to_talk = k;
        assert!(!shortcut_available(&p.keybinds, None, k));
        assert!(shortcut_available(&p.keybinds, k, k));
        assert!(shortcut_available(&p.keybinds, k, None));
        p.keybinds.push_to_talk = None;
        assert!(apply_game_keys(&mut p.keybinds));
        assert_eq!(p.keybinds.toggle_mute, k);
        assert_eq!(p.keybinds.toggle_deafen, Some(Keybind { vk: 0x79 }));
        assert!(!apply_game_keys(&mut p.keybinds));
        let q: crate::settings::Settings = serde_json::from_slice(&serde_json::to_vec(&p).unwrap()).unwrap();
        assert_eq!(p.audio, q.audio);
        assert_eq!(p.keybinds, q.keybinds);
    }
    #[test]
    fn audio9_meter_fits() {
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        fn editor() -> Element {
            rsx! {div { class:"root theme-dark",div {class:"settings",nav{class:"settings-nav"}
                div{class:"settings-body", div{class:"settings-content", MicMeter{level:-35.0,live:false,testing:true,threshold:Some(-45.0),toggle:move |_|{}}}
                div{class:"settings-close","ESC"} }
            }}}
        }
        super::super::register_fonts();
        for size in [(900, 560), (1280, 800)] {
            let mut doc = dioxus_native::DioxusDocument::new(VirtualDom::new(editor), Default::default());
            let mut vp = doc.inner.get_viewport();
            vp.window_size = size;
            doc.inner.set_viewport(vp);
            doc.inner.add_user_agent_stylesheet(super::super::STYLE);
            doc.inner.add_user_agent_stylesheet(":root { font-size: 18px; }");
            doc.initial_build();
            doc.inner.resolve(0.0);
            let rect =
                |s: &str| doc.inner.get_node(doc.inner.query_selector(s).unwrap().unwrap()).unwrap().final_layout.size;
            let bar = rect(".meter");
            assert!(bar.width >= 90. && bar.height >= 9.);
            assert!(rect(".meter-mark").width >= 2.);
            assert!(rect(".mic-test button").width >= 100.);
            assert!(rect(".mic-test button").width + bar.width <= rect(".mic-test").width);
        }
    }
    #[test]
    fn escape_from_crop_preserves_profile_editor() {
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        use std::{cell::Cell, rc::Rc};
        fn check(result: Rc<Cell<bool>>) -> Element {
            use super::super::{close_topmost, crop, use_initial_state};
            let mut state = use_initial_state(crate::settings::Settings::default);
            use_hook(move || {
                state.settings_page.set(Some(SettingsPage::Account));
                state
                    .crop
                    .set(Some(crop::CropRequest { purpose: crop::CropPurpose::Avatar, bytes: Default::default() }));
                close_topmost(state);
                let first =
                    state.crop.peek().is_none() && matches!(*state.settings_page.peek(), Some(SettingsPage::Account));
                close_topmost(state);
                result.set(first && state.settings_page.peek().is_none());
            });
            rsx! {div{}}
        }
        let result = Rc::new(Cell::new(false));
        VirtualDom::new_with_props(check, result.clone()).rebuild_in_place();
        assert!(result.get(), "Escape must dismiss the crop first");
    }

    #[test]
    fn patch_nickname_does_not_change_bio_or_login() {
        let nick = "Сова с очень длинным именем 🦉";
        for (text, expected) in [(format!("  {nick} "), Some(nick)), (String::from("   "), None)] {
            let json = serde_json::to_value(nickname_patch(&text)).unwrap();
            assert_eq!(json, serde_json::json!({"display_name": expected}));
        }
    }

    #[test]
    fn profile_controls_fit_in_settings() {
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        fn editor() -> Element {
            let mut state = super::super::use_initial_state(crate::settings::Settings::default);
            use_context_provider(|| state);
            let id = use_hook(|| {
                let id = UserId::new();
                state.users.write().insert(id, "Ш".repeat(32));
                id
            });
            rsx! {div { class:"root theme-dark",div {class:"settings",nav{class:"settings-nav"}
                div{class:"settings-body", div{class:"settings-content",h1{class:"section-title", "Мой профиль"}
                    ProfileEditor{id, username:"Friend".to_string(), banner:None, bio:String::new()}
                } div{class:"settings-close","ESC"} }
            }}}
        }
        super::super::register_fonts();
        for size in [(900, 560), (1280, 800)] {
            let mut doc = dioxus_native::DioxusDocument::new(VirtualDom::new(editor), Default::default());
            let mut vp = doc.inner.get_viewport();
            vp.window_size = size;
            doc.inner.set_viewport(vp);
            doc.inner.add_user_agent_stylesheet(super::super::STYLE);
            doc.inner.add_user_agent_stylesheet(":root { font-size: 18px; }");
            doc.initial_build();
            doc.inner.resolve(0.0);
            let rect =
                |s: &str| doc.inner.get_node(doc.inner.query_selector(s).unwrap().unwrap()).unwrap().final_layout.size;
            let card = rect(".profile-editor");
            let field = rect(".nickname-row input");
            let save = rect(".nickname-row button");
            eprintln!("{size:?} card={card:?}, field={field:?}, save={save:?}");
            assert!(field.width >= 145. && save.width >= 100. && field.width + save.width <= card.width);
            assert!(card.height <= size.1 as f32 - 120. && card.width <= size.0 as f32 - 360.);
            assert!(rect(".change-avatar").width > 80. && rect(".profile-avatar").height >= 68.);
            assert!(doc.inner.query_selector(".remove-avatar").unwrap().is_none());
        }
    }
}

/// Pick a server (with its icon), then set your name there.
#[component]
fn ServerNames(placeholder: String) -> Element {
    let state = use_context::<AppState>();
    let guilds: Vec<(GuildId, String, Option<sivryn_client_core::protocol::FileId>, String)> = state
        .guilds
        .read()
        .iter()
        .map(|g| (g.guild.id, g.guild.name.clone(), g.guild.icon_id, g.nick.clone().unwrap_or_default()))
        .collect();
    let mut selected = use_signal(|| None::<GuildId>);
    let mut open = use_signal(|| false);
    let current =
        selected.read().and_then(|id| guilds.iter().find(|g| g.0 == id).cloned()).or_else(|| guilds.first().cloned());
    let Some((gid, gname, icon, nick)) = current else { return rsx! {} };
    rsx! {
        div { class: "guild-picker",
            div { class: if *open.read() { "select-button open" } else { "select-button" }, onclick: move |_| open.toggle(),
                div { class: "guild-picker-icon", GuildIcon { name: gname.clone(), icon, size: 24 } }
                span { class: "select-value", "{gname}" }
                Svg { icon: Icon::ChevronDown, size: 16 }
            }
            if *open.read() {
                div { class: "select-menu",
                    for (id, name, icon, _) in guilds.iter().cloned() {
                        div {
                            key: "{id}",
                            class: if id == gid { "select-option guild-option selected" } else { "select-option guild-option" },
                            onclick: move |_| {
                                selected.set(Some(id));
                                open.set(false);
                            },
                            div { class: "guild-picker-icon", GuildIcon { name: name.clone(), icon, size: 24 } }
                            span { "{name}" }
                        }
                    }
                }
            }
        }
        // Keyed by server, so switching starts with that server's name.
        for g in [gid] {
            ServerNameRow { key: "{g}", guild: g, nick: nick.clone(), placeholder: placeholder.clone() }
        }
    }
}

/// Your name in one server.
#[component]
fn ServerNameRow(guild: GuildId, nick: String, placeholder: String) -> Element {
    let state = use_context::<AppState>();
    let mut value = use_signal(move || nick);
    let mut saved = use_signal(|| false);
    let save = move || {
        let Some(s) = state.session.cloned() else { return };
        let v = value.peek().trim().to_owned();
        spawn(async move {
            let nick = Some(Some(v).filter(|n| !n.is_empty()));
            match s.api.update_my_member(guild, nick, None).await {
                Ok(()) => saved.set(true),
                Err(e) => state.report(Err(e.to_string())),
            }
        });
    };
    rsx! {
        div { class: "server-name-row",
            input {
                class: "input",
                value: "{value}",
                placeholder: "{placeholder}",
                maxlength: "32",
                oninput: move |e| {
                    value.set(e.value());
                    saved.set(false);
                },
                onkeydown: move |e| {
                    if e.key() == Key::Enter {
                        save();
                    }
                },
            }
            button { class: "button small", onclick: move |_| save(),
                if *saved.read() { Svg { icon: Icon::Check, size: 14 } } else { {t("common.save")} }
            }
        }
    }
}

fn shortcut_available(keys: &Keybinds, old: Option<Keybind>, next: Option<Keybind>) -> bool {
    next.is_none() || next == old || ![keys.push_to_talk, keys.toggle_mute, keys.toggle_deafen].contains(&next)
}
fn apply_game_keys(keys: &mut Keybinds) -> bool {
    let mute = Some(Keybind { vk: 0x78 });
    let deafen = Some(Keybind { vk: 0x79 });
    if keys.toggle_mute.is_some() || keys.toggle_deafen.is_some() || [mute, deafen].contains(&keys.push_to_talk) {
        return false;
    }
    keys.toggle_mute = mute;
    keys.toggle_deafen = deafen;
    true
}
#[component]
fn MicMeter(level: f32, live: bool, testing: bool, threshold: Option<f32>, toggle: EventHandler<()>) -> Element {
    let pos = |n: f32| ((n + 80.) / 80.).clamp(0., 1.) * 100.;
    let meter = pos(level);
    let reading = if level <= -99.0 { "—".to_owned() } else { format!("{level:.0} dB") };
    rsx! {
        div{class:"mic-test",
            button{class:if testing {"button danger"}else{"button primary"},onclick:move |_|toggle.call(()),
              if testing {{t("voice.stop_test")}}else{{t("voice.start_test")}}
            }
            div {class:"meter",
                div { class: if live || (testing && threshold.is_none_or(|db|level>db)) {"meter-fill live"}else{"meter-fill"},style:"width: {meter}%;" }
                if let Some(db)=threshold { div {class:"meter-mark",style:format!("left: {}%;",pos(db).min(99.))} }
            }
            span{class:"meter-db","{reading}"}
        }
        if testing {div{class:"muted",{t("voice.local_only")}}}
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DeviceSide {
    Input,
    Output,
}

#[component]
fn VoiceDevices(
    input: String,
    output: String,
    input_options: Vec<SelectOption>,
    output_options: Vec<SelectOption>,
    oninput: EventHandler<String>,
    onoutput: EventHandler<String>,
    children: Element,
) -> Element {
    use DeviceSide::{Input, Output};
    let mut menu = use_context::<AppState>().device_menu;
    use_drop(move || menu.set(None));
    let active = *menu.read();
    let side_key = if active == Some(Input) { "input" } else { "output" };
    let trigger = |side: DeviceSide, value: &str, options: &[SelectOption]| {
        let current = options.iter().find(|o| o.value == value).map(|o| o.label.as_str()).unwrap_or_default();
        let expanded = active == Some(side);
        rsx! {
            button {
                class: if expanded {"select-button open"} else {"select-button"},
                aria_expanded: expanded,
                onclick: move |e| {e.stop_propagation(); menu.set((!expanded).then_some(side));},
                span {class:"select-value", "{current}"}
                Svg {icon: Icon::ChevronDown, size:16}
            }
        }
    };
    rsx! {
        div {class:"two-col voice-devices",
            Field {label:t("voice.input_device").to_string(), {trigger(Input,&input,&input_options)}}
            Field {label:t("voice.output_device").to_string(), {trigger(Output,&output,&output_options)}}
        }
        // Blitz draws later siblings above earlier ones. Keep the menu last in the
        // same scroll container, outside the layout of the device fields.
        div {class:"voice-controls",
            {children}
            if let Some(side) = active {
                div {class:"voice-dismiss", onclick:move |_|menu.set(None)}
                div {class:"two-col voice-popup device-{side_key}", onclick:move |e|e.stop_propagation(),
                    div {class:"field",
                        super::widgets::SelectMenu {
                            key: "{side_key}",
                            value: if side==Input {input} else {output},
                            options: if side==Input {input_options} else {output_options},
                            onchange:move |v| {
                                menu.set(None);
                                if side==Input {oninput.call(v)} else {onoutput.call(v)}
                            }
                        }
                    }
                    div {class:"field", onclick:move |_|menu.set(None)}
                }
            }
        }
    }
}

#[component]
fn VoicePage() -> Element {
    let state = use_context::<AppState>();
    let services = use_context::<Services>();
    let mut inputs = use_signal(input_devices);
    let mut outputs = use_signal(output_devices);
    let mut faults = use_signal(|| (false, false));
    let audio = state.settings.read().audio.clone();
    let mut testing = use_signal(|| false);
    let mut level = use_signal(|| -100.0f32);
    let mut transmitting = use_signal(|| false);

    // Live meter while this page is open.
    let engine = services.engine.clone();
    use_future(move || {
        let engine = engine.clone();
        async move {
            loop {
                faults.set(engine.device_failures());
                level.set(engine.level_db());
                transmitting.set(engine.transmitting());
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    });
    let engine = services.engine.clone();
    use_drop(move || engine.set_mic_test(false));

    let mut input_options = vec![opt("", t("settings.system_default"))];
    input_options.extend(inputs.read().iter().map(|d| opt(d.id.clone(), d.name.clone())));
    let mut output_options = vec![opt("", t("settings.system_default"))];
    output_options.extend(outputs.read().iter().map(|d| opt(d.id.clone(), d.name.clone())));
    let missing_in = audio.input_device.as_ref().filter(|id| !inputs.read().iter().any(|d| d.id == **id));
    let missing_out = audio.output_device.as_ref().filter(|id| !outputs.read().iter().any(|d| d.id == **id));
    if let Some(id) = missing_in {
        input_options.push(opt(id.clone(), t("voice.absent")));
    }
    if let Some(id) = missing_out {
        output_options.push(opt(id.clone(), t("voice.absent")));
    }
    let (bad_in, bad_out) = *faults.read();

    let ns = match audio.noise_suppression {
        NoiseSuppression::DeepFilter => "deepfilter",
        NoiseSuppression::RnNoise => "rnnoise",
        NoiseSuppression::WebRtc => "webrtc",
        NoiseSuppression::Off => "off",
    };
    let ns_hint = match audio.noise_suppression {
        NoiseSuppression::DeepFilter => t("voice.ns_deepfilter_hint"),
        NoiseSuppression::RnNoise => t("voice.ns_rnnoise_hint"),
        NoiseSuppression::WebRtc => t("voice.ns_webrtc_hint"),
        NoiseSuppression::Off => t("voice.ns_off_hint"),
    };
    let mode = if audio.voice_mode == VoiceMode::PushToTalk { "ptt" } else { "vad" };
    let ptt_key = state.settings.read().keybinds.push_to_talk;
    let current_level = *level.read();
    let threshold =
        (audio.voice_mode == VoiceMode::VoiceActivity && !audio.auto_sensitivity).then_some(audio.sensitivity_db);
    let test_engine = services.engine.clone();

    rsx! {
        h1 { class: "section-title", {t("settings.voice")} }
        VoiceDevices {
            input: audio.input_device.clone().unwrap_or_default(), output: audio.output_device.clone().unwrap_or_default(),
            input_options, output_options,
            oninput: move |v: String| state.update_settings(|s| s.audio.input_device = Some(v).filter(|v| !v.is_empty())),
            onoutput: move |v: String| state.update_settings(|s| s.audio.output_device = Some(v).filter(|v| !v.is_empty())),
            if missing_in.is_some() || bad_in {div{class:"audio-warning",{t("voice.input_failed")}}}
            if missing_out.is_some() || bad_out {div{class:"audio-warning",{t("voice.output_failed")}}}
            button{class:"button small",onclick:move |_|{inputs.set(input_devices());outputs.set(output_devices());},{t("voice.refresh")}}
            div { class: "two-col",
                Field { label: format!("{} · {} %", t("voice.input_volume"), (audio.input_volume * 100.0).round()),
                    Slider { value: audio.input_volume, min: 0.0, max: 2.0, steps: 40, onchange: move |v| state.update_settings(|s| s.audio.input_volume = v) }
                }
                Field { label: format!("{} · {} %", t("voice.output_volume"), (audio.output_volume * 100.0).round()),
                    Slider { value: audio.output_volume, min: 0.0, max: 2.0, steps: 40, onchange: move |v| state.update_settings(|s| s.audio.output_volume = v) }
                }
            }

            Field { label: t("voice.mic_test").to_string(), hint: t("voice.monitor_hint").to_string(),
                MicMeter{level:current_level,live:*transmitting.read(),testing:*testing.read(),threshold,
                    toggle:move |_|{let on=!*testing.peek();testing.set(on);test_engine.set_mic_test(on);}}
                if *state.deafened.read() {div{class:"audio-warning",{t("voice.test_deaf")}}}
            }

            div { class: "divider" }
            Field { label: t("voice.noise_suppression").to_string(), hint: ns_hint.to_string(),
                Segmented {
                    value: ns.to_string(),
                    options: vec![
                        opt("deepfilter", "DeepFilterNet"),
                        opt("rnnoise", "RNNoise"),
                        opt("webrtc", "WebRTC"),
                        opt("off", t("common.off")),
                    ],
                    onchange: move |v: String| state.update_settings(|s| s.audio.noise_suppression = match v.as_str() {
                        "rnnoise" => NoiseSuppression::RnNoise,
                        "webrtc" => NoiseSuppression::WebRtc,
                        "off" => NoiseSuppression::Off,
                        _ => NoiseSuppression::DeepFilter,
                    }),
                }
            }
            ToggleRow {
                label: t("voice.echo").to_string(),
                hint: t("voice.echo_hint").to_string(),
                on: audio.echo_cancellation,
                onchange: move |v| state.update_settings(|s| s.audio.echo_cancellation = v),
            }
            ToggleRow {
                label: t("voice.agc").to_string(),
                hint: t("voice.agc_hint").to_string(),
                on: audio.auto_gain,
                onchange: move |v| state.update_settings(|s| s.audio.auto_gain = v),
            }

            div { class: "divider" }
            Field { label: t("voice.mode").to_string(),
                Segmented {
                    value: mode.to_string(),
                    options: vec![opt("vad", t("voice.mode_vad")), opt("ptt", t("voice.mode_ptt"))],
                    onchange: move |v: String| state.update_settings(|s| {
                        s.audio.voice_mode = if v == "ptt" { VoiceMode::PushToTalk } else { VoiceMode::VoiceActivity }
                    }),
                }
            }
            if audio.voice_mode == VoiceMode::VoiceActivity {
                ToggleRow {
                    label: t("voice.auto_sensitivity").to_string(),
                    hint: t("voice.auto_sensitivity_hint").to_string(),
                    on: audio.auto_sensitivity,
                    onchange: move |v| state.update_settings(|s| s.audio.auto_sensitivity = v),
                }
                if !audio.auto_sensitivity {
                    Field { label: format!("{} · {} {}", t("voice.sensitivity"), audio.sensitivity_db.round(), t("units.db")), hint: t("voice.sensitivity_hint").to_string(),
                        Slider {
                            value: audio.sensitivity_db,
                            min: -80.0,
                            max: 0.0,
                            steps: 80,
                            level: Some(current_level),
                            onchange: move |v| state.update_settings(|s| s.audio.sensitivity_db = v),
                        }
                    }
                }
            } else {
                div { class: "two-col",
                    Field { label: t("keys.ptt").to_string(),
                        KeybindButton { bind: ptt_key, set: move |b| state.update_settings(|s| s.keybinds.push_to_talk = b) }
                    }
                    Field { label: format!("{} · {} {}", t("voice.ptt_release"), audio.ptt_release_ms, t("units.ms")),
                        Slider {
                            value: audio.ptt_release_ms as f32,
                            min: 0.0,
                            max: 1000.0,
                            steps: 20,
                            onchange: move |v: f32| state.update_settings(|s| s.audio.ptt_release_ms = v as u32),
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn VideoPage() -> Element {
    let state = use_context::<AppState>();
    let cameras = use_hook(list_cameras);
    let video = state.settings.read().video.clone();
    let mut camera_options = vec![opt("", t("settings.system_default"))];
    camera_options.extend(cameras.iter().map(|c| opt(c.name.clone(), c.name.clone())));
    let quality = match video.camera_quality {
        CameraQuality::P720_30 => "720",
        CameraQuality::P1080_30 => "1080",
        CameraQuality::P720_60 => "720-60",
        CameraQuality::P1080_60 => "1080-60",
    };

    rsx! {
        h1 { class: "section-title", {t("settings.video")} }
        if !media_foundation_available() {
            div { class: "callout warning", Svg { icon: Icon::Info, size: 18 } span { {t("video.no_mf")} } }
        }
        h2 { class: "subsection", {t("video.camera")} }
        div { class: "two-col",
            Field { label: t("video.camera_device").to_string(),
                if cameras.is_empty() {
                    div { class: "muted", {t("video.no_camera")} }
                } else {
                    Select {
                        value: video.camera.clone().unwrap_or_default(),
                        options: camera_options,
                        onchange: move |v: String| state.update_settings(|s| s.video.camera = Some(v).filter(|v| !v.is_empty())),
                    }
                }
            }
            Field { label: t("video.camera_quality").to_string(),
                Segmented {
                    value: quality.to_string(),
                    options: vec![
                        opt("720", "720p · 30"),
                        opt("720-60", "720p · 60"),
                        opt("1080", "1080p · 30"),
                        opt("1080-60", "1080p · 60"),
                    ],
                    onchange: move |v: String| state.update_settings(|s| s.video.camera_quality = match v.as_str() {
                        "720" => CameraQuality::P720_30,
                        "720-60" => CameraQuality::P720_60,
                        "1080-60" => CameraQuality::P1080_60,
                        _ => CameraQuality::P1080_30,
                    }),
                }
            }
        }
        div { class: "divider" }
        h2 { class: "subsection", {t("video.screen")} }
        Field { label: t("share.resolution").to_string(), hint: t("video.screen_quality_hint").to_string(),
            Segmented {
                value: format!("{:?}", video.screen_resolution),
                options: ScreenResolution::ALL.iter().map(|r| opt(format!("{r:?}"), r.label())).collect(),
                onchange: move |v: String| {
                    if let Some(r) = ScreenResolution::ALL.into_iter().find(|r| format!("{r:?}") == v) {
                        state.update_settings(|s| s.video.screen_resolution = r);
                    }
                },
            }
        }
        Field { label: t("share.fps").to_string(),
            Segmented {
                value: video.screen_fps.to_string(),
                options: SCREEN_FPS.iter().map(|f| opt(f.to_string(), format!("{f} {}", t("units.fps")))).collect(),
                onchange: move |v: String| {
                    if let Ok(f) = v.parse() {
                        state.update_settings(|s| s.video.screen_fps = f);
                    }
                },
            }
        }
        Field { label: t("share.optimize").to_string(),
            Segmented {
                value: if video.screen_hint == ContentHint::Motion { "motion".to_string() } else { "detail".to_string() },
                options: vec![opt("detail", t("share.detail")), opt("motion", t("share.motion"))],
                onchange: move |v: String| state.update_settings(|s| {
                    s.video.screen_hint = if v == "motion" { ContentHint::Motion } else { ContentHint::Detail }
                }),
            }
        }
        ToggleRow {
            label: t("share.audio").to_string(),
            hint: t("video.screen_audio_hint").to_string(),
            on: video.screen_audio,
            onchange: move |v| state.update_settings(|s| s.video.screen_audio = v),
        }
    }
}

/// Set while a keybind button records, so Escape clears the binding instead
/// of closing the settings.
pub static RECORDING_KEY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Shows a binding; click to record a new key (Escape clears it).
#[component]
fn KeybindButton(bind: Option<Keybind>, set: EventHandler<Option<Keybind>>) -> Element {
    let services = use_context::<Services>();
    let state = use_context::<AppState>();
    let mut captured = use_context::<CapturedKey>().0;
    let mut recording = use_signal(|| false);
    use_effect(move || RECORDING_KEY.store(*recording.read(), std::sync::atomic::Ordering::Relaxed));

    // Take the key the hotkey thread reports while this button is recording.
    use_effect(move || {
        let key = *captured.read();
        if let Some(key) = key
            && *recording.peek()
        {
            recording.set(false);
            captured.set(None);
            let ok = shortcut_available(&state.settings.peek().keybinds, bind, key);
            if ok {
                set.call(key);
            } else {
                state.toast(t("keys.conflict"), true);
            }
        }
    });
    let hotkeys = services.hotkeys.clone();
    use_drop(move || {
        hotkeys.cancel_capture();
        RECORDING_KEY.store(false, std::sync::atomic::Ordering::Relaxed);
    });

    let label = if *recording.read() {
        t("keys.press_key").to_string()
    } else {
        bind.map(|b| b.label()).unwrap_or_else(|| t("keys.not_set").to_string())
    };
    let hotkeys = services.hotkeys.clone();
    rsx! {
        div { class: "keybind-row",
            div {
                class: if *recording.read() { "keybind recording" } else if bind.is_some() { "keybind" } else { "keybind empty" },
                onclick: move |_| {
                    if RECORDING_KEY.swap(true,std::sync::atomic::Ordering::Relaxed){return;}
                    captured.set(None);
                    recording.set(true);
                    hotkeys.capture_next();
                },
                Svg { icon: Icon::Keyboard, size: 16 }
                span { "{label}" }
            }
            if bind.is_some() {
                IconButton { icon: Icon::X, size: 16, title: t("keys.clear"), onclick: move |_| set.call(None) }
            }
        }
    }
}

#[component]
fn KeybindsPage() -> Element {
    let state = use_context::<AppState>();
    let Keybinds { push_to_talk, toggle_mute, toggle_deafen } = state.settings.read().keybinds.clone();
    rsx! {
        h1 { class: "section-title", {t("settings.keybinds")} }
        p { class: "muted lead", {t("keys.hint")} }
        if toggle_mute.is_none() && toggle_deafen.is_none(){
            button{class:"button primary",onclick:move |_|{
                let mut keys=state.settings.peek().keybinds.clone();
                if apply_game_keys(&mut keys){state.update_settings(|s|s.keybinds=keys);}else{state.toast(t("keys.conflict"),true);}
            },{t("keys.game")}}
        }
        Field { label: t("keys.ptt").to_string(), hint: t("keys.ptt_hint").to_string(),
            KeybindButton { bind: push_to_talk, set: move |b| state.update_settings(|s| {
                s.keybinds.push_to_talk = b;
                if b.is_some() {
                    s.audio.voice_mode = VoiceMode::PushToTalk;
                }
            }) }
        }
        Field { label: t("keys.mute").to_string(),
            KeybindButton { bind: toggle_mute, set: move |b| state.update_settings(|s| s.keybinds.toggle_mute = b) }
        }
        Field { label: t("keys.deafen").to_string(),
            KeybindButton { bind: toggle_deafen, set: move |b| state.update_settings(|s| s.keybinds.toggle_deafen = b) }
        }
    }
}

#[component]
fn AppearancePage() -> Element {
    let state = use_context::<AppState>();
    let appearance = state.settings.read().appearance.clone();
    let theme = match appearance.theme {
        Theme::Dark => "dark",
        Theme::Light => "light",
        Theme::System => "system",
    };
    let language = match appearance.language {
        Language::System => "system",
        Language::Russian => "ru",
        Language::German => "de",
        Language::English => "en",
    };
    rsx! {
        h1 { class: "section-title", {t("settings.appearance")} }
        Field { label: t("appearance.theme").to_string(),
            div { class: "theme-cards",
                for (value, label) in [("dark", t("appearance.dark")), ("light", t("appearance.light")), ("system", t("appearance.system"))] {
                    div {
                        key: "{value}",
                        class: if value == theme { "theme-card active" } else { "theme-card" },
                        onclick: move |_| state.update_settings(|s| s.appearance.theme = match value {
                            "dark" => Theme::Dark,
                            "light" => Theme::Light,
                            _ => Theme::System,
                        }),
                        div { class: "theme-preview {value}",
                            div { class: "tp-rail" }
                            div { class: "tp-side" }
                            div { class: "tp-main", div { class: "tp-line" } div { class: "tp-line short" } }
                        }
                        span { "{label}" }
                    }
                }
            }
        }
        Field { label: t("appearance.language").to_string(),
            Segmented {
                value: language.to_string(),
                options: vec![
                    opt("ru", "Русский"),
                    opt("system", t("appearance.system_language")),
                    opt("de", "Deutsch"),
                    opt("en", "English"),
                ],
                onchange: move |v: String| state.update_settings(|s| s.appearance.language = match v.as_str() {
                    "ru" => Language::Russian,
                    "de" => Language::German,
                    "en" => Language::English,
                    _ => Language::System,
                }),
            }
        }
        Field { label: format!("{} · {} {}", t("appearance.font_size"), appearance.font_size, t("units.px")),
            Slider {
                value: appearance.font_size as f32,
                min: 13.0,
                max: 18.0,
                steps: 5,
                onchange: move |v: f32| state.update_settings(|s| s.appearance.font_size = v.round() as u8),
            }
        }
        ToggleRow {
            label: t("appearance.compact").to_string(),
            hint: t("appearance.compact_hint").to_string(),
            on: appearance.compact,
            onchange: move |v| state.update_settings(|s| s.appearance.compact = v),
        }
    }
}

#[component]
fn PrivacyPage() -> Element {
    let state = use_context::<AppState>();
    let settings = state.settings.read().clone();
    // The server keeps who may message you; load it once.
    let mut allow_server_dms = use_signal(|| None::<bool>);
    use_hook(move || {
        let Some(s) = state.session.cloned() else { return };
        spawn(async move {
            match s.api.me_settings().await {
                Ok(me) => allow_server_dms.set(Some(me.allow_server_dms)),
                Err(e) => state.report(Err(e.to_string())),
            }
        });
    });
    let set_allow = move |v: bool| {
        let Some(s) = state.session.cloned() else { return };
        let before = *allow_server_dms.peek();
        allow_server_dms.set(Some(v));
        spawn(async move {
            let req = UpdateMeRequest { allow_server_dms: Some(v), ..Default::default() };
            if let Err(e) = s.api.update_me(&req).await {
                allow_server_dms.set(before);
                state.report(Err(e.to_string()));
            }
        });
    };
    let blocked = state.friends.read().blocked.clone();

    rsx! {
        h1 { class: "section-title", {t("settings.privacy")} }
        if let Some(allow) = *allow_server_dms.read() {
            ToggleRow {
                label: t("privacy.server_dms").to_string(),
                hint: t("privacy.server_dms_hint").to_string(),
                on: allow,
                onchange: set_allow,
            }
        }
        ToggleRow {
            label: t("privacy.link_previews").to_string(),
            hint: t("privacy.link_previews_hint").to_string(),
            on: settings.link_previews,
            onchange: move |v| state.update_settings(|s| s.link_previews = v),
        }
        Field { label: t("privacy.blocked").to_string(),
            if blocked.is_empty() {
                div { class: "muted", {t("privacy.blocked_none")} }
            }
            div { class: "user-rows",
                for u in blocked {
                    div { key: "{u.id}", class: "user-row",
                        Avatar { name: u.display_name.clone().unwrap_or_else(|| u.username.clone()), id: Some(u.id), size: 32 }
                        span { class: "user-row-name", "{u.display_name.clone().unwrap_or_else(|| u.username.clone())}" }
                        span { class: "muted small", "@{u.username}" }
                        span { class: "topbar-spacer" }
                        button {
                            class: "button small",
                            onclick: {
                                let id = u.id;
                                move |_| {
                                    let Some(s) = state.session.cloned() else { return };
                                    spawn_forever(async move {
                                        state.report(s.api.unblock(id).await.map_err(|e| e.to_string()));
                                        state.report(state.refresh_friends().await);
                                    });
                                }
                            },
                            {t("menu.unblock")}
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn NotificationsPage() -> Element {
    let state = use_context::<AppState>();
    let settings = state.settings.read().clone();
    rsx! {
        h1 { class: "section-title", {t("settings.notifications")} }
        ToggleRow {
            label: t("notify.sounds").to_string(),
            hint: t("notify.sounds_hint").to_string(),
            on: settings.audio.sounds,
            onchange: move |v| state.update_settings(|s| s.audio.sounds = v),
        }
        ToggleRow {
            label:t("daily.presence").to_string(),hint:t("daily.hint").to_string(),
            on:settings.notifications.presence,onchange:move |v|state.update_settings(|s|s.notifications.presence=v),
        }
        ToggleRow {
            label: t("notify.messages").to_string(),
            hint: t("notify.messages_hint").to_string(),
            on: settings.notifications.message_sound,
            onchange: move |v| state.update_settings(|s| s.notifications.message_sound = v),
        }
        ToggleRow {
            label: t("notify.desktop").to_string(),
            hint: t("notify.desktop_hint").to_string(),
            on: settings.notifications.desktop,
            onchange: move |v| state.update_settings(|s| s.notifications.desktop = v),
        }
    }
}

/// Starting with Windows and the notification area.
#[component]
fn WindowsPage() -> Element {
    let state = use_context::<AppState>();
    let s = state.settings.read().clone();
    let installed = use_hook(crate::updater::is_installed);
    rsx! {
        h1 { class: "section-title", {t("settings.windows")} }
        ToggleRow {
            label: t("windows.autostart").to_string(),
            hint: Some(if installed { t("windows.autostart_hint") } else { t("windows.autostart_not_installed") }.to_string()),
            on: s.autostart && installed,
            onchange: move |v| state.update_settings(|s| s.autostart = v),
        }
        ToggleRow {
            label: t("windows.start_minimized").to_string(),
            hint: Some(t("windows.start_minimized_hint").to_string()),
            on: s.start_minimized,
            onchange: move |v| state.update_settings(|s| s.start_minimized = v),
        }
        ToggleRow {
            label: t("windows.close_to_tray").to_string(),
            hint: Some(t("windows.close_to_tray_hint").to_string()),
            on: s.close_to_tray,
            onchange: move |v| state.update_settings(|s| s.close_to_tray = v),
        }
    }
}

#[component]
fn AboutPage() -> Element {
    let hw = use_hook(HardwareEncoders::detect);
    let mut state = use_context::<AppState>();
    let version = env!("CARGO_PKG_VERSION");
    let build = env!("VORKIRI_BUILD");
    let yes_no = |b: bool| if b { t("common.yes") } else { t("common.no") };
    rsx! {
        h1 { class: "section-title", {t("settings.about")} }
        div { class: "about-hero",
            super::icons::Logo { size: 56 }
            div {
                div { class: "account-name", "Vorkiri" }
                div { class: "muted", "{t(\"about.version\")} {version} · {t(\"about.build\")} {build}" }
            }
        }

        h2 { class: "subsection", {t("about.media")} }
        div { class: "info-grid",
            div { class: "info-label", "AV1 (GPU)" }
            div { {yes_no(hw.supports(VideoCodec::Av1))} }
            div { class: "info-label", "H.264 (GPU)" }
            div { {yes_no(hw.supports(VideoCodec::H264))} }
            div { class: "info-label", "Media Foundation" }
            div { {yes_no(media_foundation_available())} }
        }
        div {class:"net-row",style:"flex-wrap:wrap;",
            button {id:"vorkiri-source",class:"button small",onclick:move |_| open_local(state,LocalDoc::Source),{t("about.source")}}
            button {id:"show-credits",class:"button small",onclick:move |_| state.settings_page.set(Some(SettingsPage::Credits)),{t("about.credits")}}
        }
    }
}

const THIRD_PARTY_NOTICES: &str = "Third-Party-Licenses.zip";
const RELEASE_SOURCE: &str = concat!("https://github.com/Ramiras88/Vorkiri/releases/tag/v", env!("VORKIRI_VERSION"));

#[derive(Clone, Copy)]
enum LocalDoc {
    Source,
    Notices,
    License,
    Dependencies,
    Fonts,
}
impl LocalDoc {
    fn resolve(self, dir: &std::path::Path) -> Option<std::path::PathBuf> {
        let path = dir.join(match self {
            Self::Source => "Source.zip",
            Self::Notices => THIRD_PARTY_NOTICES,
            Self::License => "legal23/AGPL-3.0.txt",
            Self::Dependencies => "legal23/DEPENDENCIES.txt",
            Self::Fonts => "legal23/Fonts",
        });
        let canonical = path.canonicalize().ok()?;
        if !canonical.starts_with(dir.canonicalize().ok()?) {
            return None;
        }
        let valid = match self {
            Self::Source | Self::Notices => {
                path.is_file() && !path.is_symlink() && canonical.extension()?.eq_ignore_ascii_case("zip")
            }
            Self::Fonts => path.join("OFL.txt").is_file() && path.join("TWEMOJI-LICENSE.txt").is_file(),
            _ => path.is_file() && canonical.extension()?.eq_ignore_ascii_case("txt"),
        };
        valid.then_some(path)
    }
}
fn open_local(state: AppState, doc: LocalDoc) {
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    use windows::core::{HSTRING, w};
    let opened = std::env::current_exe().ok().and_then(|exe| doc.resolve(exe.parent()?)).is_some_and(|path| {
        // SAFETY: user action, fixed local document, archive or directory, no command line.
        unsafe {
            ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL).0 as isize > 32
        }
    });
    if !opened {
        state.toast(t("about.unavailable"), true);
    }
}
#[component]
fn CreditsPage() -> Element {
    let mut state = use_context::<AppState>();
    rsx! {
        h1{class:"section-title",{t("about.credits")}}
        div{class:"net-page",
            button{id:"back-about",class:"button small",onclick:move |_| state.settings_page.set(Some(SettingsPage::About)),{t("settings.about")}}
            div {class:"net-page",
                div {class:"account-name","Vorkiri"}
                div {"AGPL-3.0-or-later"}
                div {class:"muted",{t("about.notice")}}
                div { class: "net-row", style: "flex-wrap:wrap;",
                    button {id:"license-text",class:"button small",onclick:move |_| open_local(state,LocalDoc::License),{t("about.license")}}
                    button { id: "release-source", class: "button small",
                        onclick: move |_| crate::files::open_link(RELEASE_SOURCE),
                        {t("about.release_source")}
                    }
                }
                div { class: "muted small", {RELEASE_SOURCE} }
            }
            div{class:"net-page",
                h2 {class:"subsection",{t("about.original")}}
                div {"Sivryn © The Sivryn Contributors"}
                button {id:"original-source",class:"button small", onclick:move |_|crate::files::open_link("https://github.com/RTBGG/Sivryn"), "github.com/RTBGG/Sivryn"}
            }
            h2 {class:"subsection",{t("about.components")}}
            button { id: "third-party-notices", class: "button small",
                onclick: move |_| open_local(state, LocalDoc::Notices),
                {t("about.notices")}
            }
            div { class: "muted small", {THIRD_PARTY_NOTICES} }
            div {class:"muted small","Inter — SIL OFL 1.1 • Twemoji — CC BY 4.0 • Twemoji COLR — Apache 2.0"}
            div {class:"net-row",style:"flex-wrap:wrap;",
                button {class:"button small",onclick:move |_|open_local(state,LocalDoc::Fonts),"Inter / Twemoji"}
                button {class:"button small",id:"dependencies",onclick:move |_|open_local(state,LocalDoc::Dependencies),{t("about.libraries")}}
            }
        }
    }
}
#[cfg(test)]
mod device_tests {
    use super::*;
    use crate::ui;
    use blitz_dom::{
        Document,
        input_editing::input_events::{BlitzMouseButtonEvent, MouseEventButton, MouseEventButtons, UiEvent},
    };
    use dioxus_native::{DioxusDocument, prelude::dioxus_core::VirtualDom};
    use std::{cell::Cell, rc::Rc};
    fn panel(handle: Rc<Cell<Option<AppState>>>) -> Element {
        let mut state = ui::use_initial_state(crate::settings::Settings::default);
        use_context_provider(|| state);
        use_hook(move || {
            state.settings_page.set(Some(SettingsPage::Voice));
            handle.set(Some(state));
        });
        let options = || {
            (0..15)
                .map(|i| {
                    opt(
                        i.to_string(),
                        if i == 0 {
                            "Как в системе".to_string()
                        } else {
                            format!("Устройство гарнитуры SteelSeries Sonar — очень длинное имя {i}")
                        },
                    )
                })
                .collect::<Vec<_>>()
        };
        rsx! { div {class:"root theme-dark",div {class:"settings",nav {class:"settings-nav"}
            div {class:"settings-body", div {class:"settings-content",
                h1 {class:"section-title",{t("settings.voice")}}
                VoiceDevices { input:"2".to_owned(),output:"3".to_owned(),input_options:options(),output_options:options(),
                    oninput:move |v|state.settings.write().audio.input_device=Some(v),
                    onoutput:move |v|state.settings.write().audio.output_device=Some(v),
                    button {class:"button small",onclick:move |_| -> () {panic!("underlying refresh")},{t("voice.refresh")}}
                    Field {label:"Громкость микрофона",Slider {value:1.,min:0.,max:2.,steps:40,onchange:move |_| -> () {panic!("underlying slider")}}}
                    div {class:"divider",style:"height:600px"}
                }
            } div {class:"settings-close","ESC"} }
        }}}
    }
    fn refresh(d: &mut DioxusDocument) {
        for _ in 0..10 {
            if !d.poll(None) {
                break;
            }
        }
        d.inner.resolve(0.);
    }
    fn rect(d: &DioxusDocument, sel: &str) -> (f32, f32, f32, f32) {
        let id = d.inner.query_selector(sel).unwrap().unwrap_or_else(|| panic!("missing {sel}"));
        let n = d.inner.get_node(id).unwrap();
        let pos = n.absolute_position(0., 0.);
        let sz = n.final_layout.size;
        (pos.x, pos.y, sz.width, sz.height)
    }
    fn click(d: &mut DioxusDocument, sel: &str) {
        let (x, y, w, h) = rect(d, sel);
        let event = |held| BlitzMouseButtonEvent {
            x: x + w / 2.,
            y: y + h / 2.,
            button: MouseEventButton::Main,
            buttons: if held { MouseEventButtons::Primary } else { MouseEventButtons::empty() },
            mods: Modifiers::empty(),
        };
        for e in [UiEvent::MouseMove(event(false)), UiEvent::MouseDown(event(true)), UiEvent::MouseUp(event(false))] {
            d.handle_ui_event(e);
            refresh(d);
        }
    }
    #[test]
    fn about_and_credits_local_archives_are_distinct() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("vorkiri-credits-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("Source.zip");
        let notices = dir.join("Third-Party-Licenses.zip");
        fs::write(&source, b"source").unwrap();
        assert_eq!(LocalDoc::Notices.resolve(&dir), None);
        fs::create_dir(&notices).unwrap();
        assert_eq!(LocalDoc::Notices.resolve(&dir), None);
        fs::remove_dir(&notices).unwrap();
        fs::write(&notices, b"notices").unwrap();
        assert_eq!(LocalDoc::Notices.resolve(&dir), Some(notices.clone()));
        assert_eq!(LocalDoc::Source.resolve(&dir), Some(source.clone()));
        fs::remove_file(source).unwrap();
        assert_eq!(LocalDoc::Source.resolve(&dir), None);
        fs::remove_file(notices).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[tokio::test(flavor = "current_thread")]
    async fn brand23_about_and_credits() {
        fn about() -> Element {
            let mut state = ui::use_initial_state(crate::settings::Settings::default);
            use_context_provider(|| state);
            use_hook(move || {
                state.settings_page.set(Some(SettingsPage::About));
            });
            rsx! {div { class:"root theme-dark", SettingsView{} }}
        }
        fn text(d: &DioxusDocument) -> String {
            let id = d.inner.query_selector(".settings-content").unwrap().unwrap();
            d.inner.get_node(id).unwrap().text_content()
        }
        ui::register_fonts();
        for (w, h, size) in [(900, 560, 18), (1280, 800, 16)] {
            let mut d = DioxusDocument::new(VirtualDom::new(about), Default::default());
            let mut vp = d.inner.get_viewport();
            vp.window_size = (w, h);
            d.inner.set_viewport(vp);
            d.inner.add_user_agent_stylesheet(ui::STYLE);
            d.inner.add_user_agent_stylesheet(&format!(":root {{font-size:{size}px;}}"));
            d.initial_build();
            refresh(&mut d);
            let top = text(&d);
            assert!(
                top.contains("Vorkiri") && !top.contains("Sivryn") && !top.contains("RTBGG"),
                "upstream belongs in credits only"
            );
            assert!(
                top.contains("0.1.0")
                    && top.contains(env!("VORKIRI_BUILD"))
                    && top.contains("AV1")
                    && !top.contains("автоматически")
            );
            for id in ["#vorkiri-source", "#show-credits"] {
                let (x, _, width, height) = rect(&d, id);
                assert!(x > 0. && width > 30. && height >= 28. && x + width <= w as f32, "{id} {x} {width} {height}");
            }
            let pane = d.inner.query_selector(".settings-body").unwrap().unwrap();
            d.inner.scroll_node_by(pane, 0., -2000.);
            refresh(&mut d);
            click(&mut d, "#show-credits");
            let credits = text(&d);
            assert!(
                credits.contains("The Sivryn Contributors")
                    && credits.contains("AGPL-3.0-or-later")
                    && credits.contains("Inter")
            );
            assert!(credits.contains("Third-Party-Licenses.zip"));
            assert!(credits.contains(&format!(
                "https://github.com/Ramiras88/Vorkiri/releases/tag/v0.1.0.{}",
                env!("VORKIRI_BUILD")
            )));
            for id in ["#original-source", "#license-text", "#dependencies", "#third-party-notices", "#release-source"]
            {
                let (x, _, width, height) = rect(&d, id);
                assert!(x > 0. && width > 30. && height >= 28. && x + width <= w as f32, "{id} {x} {width} {height}");
            }
            click(&mut d, "#back-about");
            assert_eq!(text(&d), top);
            assert!(d.inner.query_selector("#local-update").unwrap().is_none());
            assert!(d.inner.query_selector("#update-save").unwrap().is_none());
            assert_eq!(text(&d), top);
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn device_menu_overlays_controls() {
        ui::register_fonts();
        for (w, h, size) in [(1280, 720, 16), (900, 560, 18)] {
            let handle = Rc::new(Cell::new(None));
            let mut d = DioxusDocument::new(VirtualDom::new_with_props(panel, handle.clone()), Default::default());
            let mut vp = d.inner.get_viewport();
            vp.window_size = (w, h);
            d.inner.set_viewport(vp);
            d.inner.add_user_agent_stylesheet(ui::STYLE);
            d.inner.add_user_agent_stylesheet(&format!(":root {{font-size:{size}px;}}"));
            d.initial_build();
            refresh(&mut d);
            let state = handle.get().unwrap();
            let layout = |d: &DioxusDocument| [".button.small", ".slider", ".divider"].map(|s| rect(d, s));
            let before = layout(&d);
            let mic = ".two-col > .field:first-child .select-button";
            let out = ".two-col > .field:last-child .select-button";
            for trigger in [mic, out] {
                let (x, y, width, height) = rect(&d, trigger);
                click(&mut d, trigger);
                let (left, top, mw, mh) = rect(&d, ".select-menu");
                println!(
                    "{w} {trigger} button={x},{y} {width}x{height} menu={left},{top} {mw}x{mh} refresh={} -> {}",
                    before[0].1,
                    layout(&d)[0].1
                );
                assert_eq!(before, layout(&d));
                assert!((x - left).abs() <= 1. && (mw - width).abs() <= 1. && (top - y - height - 4.).abs() <= 1.);
                assert!(mh > 100. && mh <= 220. && top + mh < h as f32);
                click(&mut d, ".select-option:nth-child(2)");
                assert!(d.inner.query_selector(".select-menu").unwrap().is_none());
                let audio = state.settings.peek().audio.clone();
                assert_eq!(if trigger == mic { audio.input_device } else { audio.output_device }.as_deref(), Some("1"));
                assert_eq!(before, layout(&d));
            }
            click(&mut d, mic);
            click(&mut d, out);
            assert!(*state.device_menu.peek() == Some(DeviceSide::Output));
            let list = d.inner.query_selector(".select-menu").unwrap().unwrap();
            d.inner.scroll_node_by(list, 0., -180.);
            refresh(&mut d);
            assert!(d.inner.get_node(list).unwrap().scroll_offset.y.abs() > 0.);
            assert_eq!(layout(&d), before);
            click(&mut d, ".voice-popup > .field:last-child");
            assert!(state.device_menu.peek().is_none());
            click(&mut d, mic);
            ui::close_topmost(state);
            refresh(&mut d);
            assert!(state.device_menu.peek().is_none());
            assert!(*state.settings_page.peek() == Some(SettingsPage::Voice));
        }
    }
}
