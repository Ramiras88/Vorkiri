//! Main layout: server rail, sidebar (guild channels or friends and DMs),
//! the user panel, the content area and dialogs.

use dioxus_native::prelude::dioxus_core::spawn_forever;
use dioxus_native::prelude::*;
use sivryn_client_core::protocol::api::GuildWithChannels;
use sivryn_client_core::protocol::model::{ChannelKind, UserStatus};
use sivryn_client_core::protocol::{ChannelId, GuildId, UserId};

use super::guild_settings::{GuildIcon, GuildSettings};
use super::icons::{Icon, Logo, Svg};
use super::widgets::{Avatar, IconButton, StatusDot};
use super::{AppState, Connection, Modal, SettingsPage, call, channels, chat_view, home, menu, profile, settings_view};
use crate::i18n::t;

#[component]
pub fn Shell() -> Element {
    let state = use_context::<AppState>();
    let channel = *state.channel.read();
    let home = *state.home.read();
    let drag = *state.drag_over.read();
    let lobby = channel
        .filter(|id| state.call.read().is_none() && state.channel_kind(*id).is_some_and(|k| k != ChannelKind::Voice));

    rsx! {
        div { class: "app",
            // Sliders, hover and the zoom overview listen on the window's root
            // (overlays such as fullscreen lie outside this element).
            onmousemove: move |e| {
                super::resize::on_move(state, &e);
                super::dnd::on_move(state, &e);
            },
            onmouseup: move |_| {
                super::resize::finish(state);
                super::dnd::finish(state);
            },
            GuildRail {}
            div { class: "sidebar-wrap", style: "width: {super::resize::width(&state, super::resize::Pane::Sidebar)}px;",
                Sidebar {}
                super::resize::ResizeHandle { pane: super::resize::Pane::Sidebar }
            }
            main { class: if lobby.is_some(){"main night-lobby"}else{"main"},
                onmousemove: move |_| super::dnd::clear_target(state),
                if *state.connection.read() == Connection::Offline {
                    div { class: "offline-bar", {t("shell.offline")} }
                }
                if let Some(id)=lobby { LobbyBar{channel:id} }
                match channel.and_then(|c| state.channel_kind(c)) {
                    Some(ChannelKind::Voice) => rsx! { call::VoiceArea { channel: channel.unwrap() } },
                    Some(_) => rsx! { chat_view::ChatView { key: "{channel.unwrap()}", channel: channel.unwrap() } },
                    None if home => rsx! { home::FriendsPage {} },
                    None => rsx! { Welcome {} },
                }
                if let Some(id)=lobby { LobbyDock{channel:id} }
                if drag {
                    div { class: "drop-overlay",
                        div { class: "drop-card",
                            Svg { icon: Icon::Upload, size: 40 }
                            div { class: "drop-title", {t("chat.drop_here")} }
                            div { class: "muted", {t("chat.drop_hint")} }
                        }
                    }
                }
            }
            if state.modal.read().is_some() {
                ModalView {}
            }
            if state.settings_page.read().is_some() {
                settings_view::SettingsView {}
            }
            // Above the settings and dialogs it is opened from.
            super::crop::CropDialog {}
            // Last, so it's painted above everything.
            super::dnd::DragGhost {}
        }
    }
}

/// Show the same room before a call as during it. Only use channels visible to this member.
#[component]
fn LobbyBar(channel: ChannelId) -> Element {
    let mut state = use_context::<AppState>();
    let label = state
        .guild_of(channel)
        .and_then(|id| state.guild(id))
        .map(|g| if g.name.eq_ignore_ascii_case("Vorkiri") { t("lobby.room").to_owned() } else { g.name })
        .unwrap_or_else(|| t("home.title").to_owned());
    let unread = state.home_unread() + state.guilds.read().iter().map(|g| state.guild_unread(g.guild.id)).sum::<u32>();
    let connection = *state.connection.read();
    let status = match connection {
        Connection::Online => t("status.online"),
        Connection::Connecting => t("shell.connecting"),
        Connection::Offline => t("shell.offline_short"),
    };
    rsx! {header {class:"lobby-bar",
        if unread>0 {span{class:"lobby-count","{count_label(unread)}"}}
        span{class:"lobby-label",title:"{label}","{label}"}
        span{class:"topbar-spacer"}
        span{class:if connection==Connection::Online{"lobby-online"}else{"muted"},
            if connection==Connection::Online {span{class:"line-dot"}}
            "{status}"
        }
        if let Some(guild)=state.guild_of(channel).filter(|id|state.permissions(*id).allows(sivryn_client_core::protocol::permissions::Permissions::CREATE_INVITE)){
            button{class:"night-btn lobby-invite",title:t("invite.title"),disabled:connection!=Connection::Online,onclick:move |_|menu::run(state,menu::MenuAction::Invite(guild)),Svg{icon:Icon::UserPlus,size:17}}
        }
        settings_view::ProfileButton{}
        IconButton{icon:Icon::Settings,size:19,title:t("settings.title"),onclick:move |_|state.settings_page.set(Some(SettingsPage::Voice))}
    }}
}

#[component]
fn LobbyDock(channel: ChannelId) -> Element {
    use sivryn_client_core::protocol::permissions::Permissions;
    let state = use_context::<AppState>();
    let muted = *state.muted.read() || *state.deafened.read();
    let deaf = *state.deafened.read();
    let private = state.channel_kind(channel).is_some_and(|k| k.is_private());
    let guild_id = state.guild_of(channel);
    let rooms = state
        .guilds
        .read()
        .iter()
        .filter(|g| Some(g.guild.id) == guild_id)
        .flat_map(|g| {
            g.channels.iter().filter(|c| c.kind == ChannelKind::Voice && g.guild.afk_channel_id != Some(c.id))
        })
        .filter(|c| state.channel_permissions(c.id).allows(Permissions::CONNECT))
        .map(|c| c.id)
        .collect::<Vec<_>>();
    let connecting = state.connecting.read().is_some();
    let enabled = !connecting && *state.connection.read() == Connection::Online;
    let target = if private {
        Some(channel)
    } else if rooms.len() == 1 {
        rooms.first().copied()
    } else {
        None
    };
    rsx! {footer{class:"lobby-dock",
        button {class:if muted{"night-btn lobby-mic night-alert"}else{"night-btn lobby-mic"},aria_pressed:"{muted}",title:if muted{t("call.unmute")}else{t("call.mute")},onclick:move |_|state.set_muted(!muted),
            Svg{icon:if muted{Icon::MicOff}else{Icon::Mic},size:18}
            if muted {{t("lobby.muted")}} else {{t("lobby.ready")}}
        }
        IconButton{icon:if deaf{Icon::HeadphonesOff}else{Icon::Headphones},size:19,title:if deaf{t("call.undeafen")}else{t("call.deafen")},onclick:move |_|state.set_deafened(!deaf)}
        span{class:"topbar-spacer"}
        if let Some(id)=target {
            if !private {span{class:"lobby-target","{state.channel_name(id)}"}}
            button{class:if enabled{"night-btn lobby-join"}else{"night-btn lobby-join busy"}, disabled:!enabled,
                onclick:move |_|{
                    if !enabled || state.connecting.peek().is_some() || state.call.peek().is_some(){return;}
                    if private {call::start(state,channel,false)} else {call::join_channel(state,id)}
                },
                Svg{icon:Icon::Phone,size:18}
                if connecting {{t("call.connecting")}}else if private {{t("call.start")}}else{{t("lobby.join")}}
            }
        }else if !rooms.is_empty() {
            span{class:"lobby-target",{t("lobby.choose")}}
        }
    }}
}

#[component]
fn Welcome() -> Element {
    let mut state = use_context::<AppState>();
    let has_guilds = !state.guilds.read().is_empty();
    rsx! {
        div { class: "empty-state",
            Logo { size: 64 }
            if has_guilds {
                h2 { {t("shell.pick_channel")} }
                p { class: "muted", {t("shell.pick_channel_hint")} }
            } else {
                h2 { {t("shell.no_servers")} }
                p { class: "muted", {t("shell.no_servers_hint")} }
                div { class: "row",
                    button { class: "button primary", onclick: move |_| state.modal.set(Some(Modal::CreateGuild)), {t("shell.create_server")} }
                    button { class: "button", onclick: move |_| state.modal.set(Some(Modal::JoinGuild)), {t("shell.join_server")} }
                }
            }
        }
    }
}

pub(super) fn select_guild(mut state: AppState, id: GuildId) {
    let switching = *state.home.peek() || *state.guild.peek() != Some(id);
    state.home.set(false);
    if switching {
        state.guild.set(Some(id));
        // Back to the guild's first text channel, like other chat apps.
        let first = state
            .guilds
            .peek()
            .iter()
            .find(|g| g.guild.id == id)
            .and_then(|g| g.channels.iter().find(|c| c.kind == ChannelKind::Text).map(|c| c.id));
        state.channel.set(first);
        state.voice_chat.set(false);
        if let Some(c) = first
            && state.visible() == Some(c)
        {
            state.mark_read(c);
        }
        state.update_settings(|s| s.last_guild = Some(id));
        spawn_forever(state.refresh_voice());
    }
}

/// "99+" style counter text.
fn count_label(n: u32) -> String {
    if n > 99 { "99+".into() } else { n.to_string() }
}

#[component]
fn GuildRail() -> Element {
    let mut state = use_context::<AppState>();
    let home = *state.home.read();
    let selected = if home { None } else { *state.guild.read() };
    let me = state.me();
    // DMs with unread messages appear under the logo, like elsewhere.
    let unread_dms: Vec<(ChannelId, String, Option<UserId>, u32)> = state
        .dms
        .read()
        .iter()
        .filter_map(|d| {
            let n = state.unread_count(d.channel.id);
            (n > 0).then(|| {
                let partner = d.members.iter().find(|u| Some(u.id) != me).map(|u| u.id);
                (d.channel.id, state.dm_title(d), partner, n)
            })
        })
        .collect();
    let home_count = state.home_unread();
    let dragging_guild = matches!(super::dnd::active(&state), Some(super::dnd::DragItem::Guild(_)));
    let target = super::dnd::target(&state);

    rsx! {
        nav { class: "rail",
            div { class: "rail-entry",
                div { class: if home { "rail-pill active" } else { "rail-pill" } }
                div { class: if home { "rail-logo active" } else { "rail-logo" }, title: t("home.title"), onclick: move |_| state.open_last_dm(),
                    Logo { size: 48 }
                    if home_count > 0 {
                        span { class: "rail-badge", "{count_label(home_count)}" }
                    }
                }
            }
            for (id, title, partner, n) in unread_dms {
                div { key: "{id}", class: "rail-entry",
                    div { class: "rail-pill unread" }
                    div { class: "rail-dm", title: "{title}", onclick: move |_| state.open_channel(id),
                        Avatar { name: title.clone(), id: partner, size: 48 }
                        span { class: "rail-badge", "{count_label(n)}" }
                    }
                }
            }
            div { class: "rail-sep" }
            for g in state.guilds.read().iter() {
                {
                    let id = g.guild.id;
                    let active = Some(id) == selected;
                    let unread = state.guild_unread(id);
                    rsx! {
                        div { key: "{id}", class: "rail-entry",
                            if target == Some(super::dnd::DropTarget::BeforeGuild(id)) {
                                div { class: "rail-drop-line before" }
                            }
                            div { class: if active { "rail-pill active" } else if unread > 0 { "rail-pill unread" } else { "rail-pill" } }
                            div { class: "rail-icon-wrap",
                                div {
                                    class: if active { "rail-item active" } else { "rail-item" },
                                    title: "{g.guild.name}",
                                    onclick: move |_| {
                                        // The release of a drag isn't a click.
                                        if !super::dnd::just_dragged() {
                                            select_guild(state, id);
                                        }
                                    },
                                    onmousedown: move |e| {
                                        if let Some((x, y)) = menu::right_click(&e) {
                                            menu::open(state, x, y, menu::guild_items(state, id));
                                        } else {
                                            super::dnd::begin(state, id, super::dnd::DragItem::Guild(id), &e);
                                        }
                                    },
                                    GuildIcon { name: g.guild.name.clone(), icon: g.guild.icon_id, size: 48 }
                                }
                                if unread > 0 {
                                    span { class: "rail-badge", "{count_label(unread)}" }
                                }
                            }
                            // While a server is dragged: its top half drops before
                            // this one, the bottom half after it.
                            if dragging_guild {
                                div { class: "drop-zones",
                                    div { class: "drop-zone", onmousemove: move |_| super::dnd::set_target(state, super::dnd::DropTarget::BeforeGuild(id)) }
                                    div { class: "drop-zone", onmousemove: move |_| super::dnd::set_target(state, super::dnd::DropTarget::AfterGuild(id)) }
                                }
                            }
                            if target == Some(super::dnd::DropTarget::AfterGuild(id)) {
                                div { class: "rail-drop-line after" }
                            }
                        }
                    }
                }
            }
            div { class: "rail-entry",
                div { class: "rail-pill" }
                div { class: "rail-item add", title: t("shell.create_server"), onclick: move |_| state.modal.set(Some(Modal::CreateGuild)),
                    Svg { icon: Icon::Plus, size: 22 }
                }
            }
            div { class: "rail-entry",
                div { class: "rail-pill" }
                div { class: "rail-item add", title: t("shell.join_server"), onclick: move |_| state.modal.set(Some(Modal::JoinGuild)),
                    Svg { icon: Icon::LogIn, size: 20 }
                }
            }
        }
    }
}

#[component]
fn Sidebar() -> Element {
    let state = use_context::<AppState>();
    if *state.home.read() {
        return rsx! {
            aside { class: "sidebar",
                div { class: "sidebar-header", span { class: "guild-title", {t("home.title")} } }
                home::HomeSidebar {}
                VoicePanel {}
                if state.session.read().is_some() { UserPanel {} }
            }
        };
    }
    let guild = state.guilds.read().iter().find(|g| Some(g.guild.id) == *state.guild.read()).cloned();
    let Some(guild) = guild else {
        return rsx! {
            aside { class: "sidebar",
                div { class: "sidebar-header", "Vorkiri" }
                div { class: "channel-list" }
                VoicePanel {}
                if state.session.read().is_some() { UserPanel {} }
            }
        };
    };
    rsx! {
        aside { class: "sidebar",
            channels::GuildHeader { key: "{guild.guild.id}", guild: guild.guild.id, name: guild.guild.name.clone() }
            channels::ChannelList { guild: guild.clone() }
            VoicePanel {}
            if state.session.read().is_some() { UserPanel {} }
        }
    }
}

/// Shown while connected to voice: where you are, plus quick controls.
#[component]
fn VoicePanel() -> Element {
    let mut state = use_context::<AppState>();
    let call = state.call.read();
    let Some(c) = call.as_ref() else { return rsx! {} };
    let channel = c.channel;
    let name = state.channel_name(channel);
    let (sharing, camera_on) = (c.sharing, c.camera_on);
    drop(call);

    rsx! {
        div { class: "voice-panel",
            div { class: "voice-status",
                div {
                    class: "voice-connected",
                    onclick: move |_| state.channel.set(Some(channel)),
                    span { class: "status-dot online" }
                    div {
                        div { class: "voice-title", {t("call.connected")} }
                        div { class: "voice-sub", "{name}" }
                    }
                }
                IconButton { icon: Icon::PhoneOff, class: "danger-ghost", title: t("call.leave"), onclick: move |_| call::hang_up(state) }
            }
            div { class: "voice-actions",
                if camera_on {
                    IconButton { icon: Icon::Video, class: "active", size: 18, title: t("call.camera_off"), onclick: move |_| call::toggle_camera(state) }
                } else {
                    IconButton { icon: Icon::VideoOff, size: 18, title: t("call.camera_on"), onclick: move |_| call::toggle_camera(state) }
                }
                if sharing {
                    IconButton { icon: Icon::MonitorOff, class: "active", size: 18, title: t("call.stop_share"), onclick: move |_| call::stop_share(state) }
                } else {
                    IconButton { icon: Icon::MonitorUp, size: 18, title: t("call.share"), onclick: move |_| state.modal.set(Some(Modal::PickScreen)) }
                }
            }
        }
    }
}

#[component]
fn UserPanel() -> Element {
    let mut state = use_context::<AppState>();
    let services = use_context::<super::Services>();
    // Poll the engine so the avatar ring follows your own voice.
    let mut speaking = use_signal(|| false);
    use_future(move || {
        let engine = services.engine.clone();
        async move {
            loop {
                let now = engine.transmitting();
                if *speaking.peek() != now {
                    speaking.set(now);
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    });
    let session = state.session.read();
    let Some(s) = session.as_ref() else { return rsx! {} };
    let id = s.user.id;
    drop(session);
    let name = state.username(id);
    let my_status = *state.my_status.read();
    let muted = *state.muted.read() || state.in_afk_channel();
    let deafened = *state.deafened.read();
    let in_call = state.call.read().is_some();
    let connection = *state.connection.read();
    let (status, shown) = match connection {
        Connection::Online => (status_label(my_status), Some(my_status)),
        Connection::Connecting => (t("shell.connecting"), Some(UserStatus::Idle)),
        Connection::Offline => (t("shell.offline_short"), None),
    };

    rsx! {
        div { class: "user-panel",
            div {
                class: "user-info",
                title: t("profile.status_menu"),
                onclick: move |e| {
                    let p = e.client_coordinates();
                    menu::open(state, p.x.max(8.0), (p.y - 250.0).max(8.0), menu::status_items(state));
                },
                div { class: "member-avatar",
                    Avatar { name: name.clone(), id: Some(id), size: 34, speaking: in_call && *speaking.read() }
                    StatusDot { status: shown, class: "panel" }
                }
                div { class: "user-text",
                    div { class: "user-name", "{name}" }
                    div { class: "user-status", "{status}" }
                }
            }
            div { class: "user-actions",
                if muted || deafened {
                    IconButton { icon: Icon::MicOff, class: "alert", size: 18, title: t("call.unmute"), onclick: move |_| state.set_muted(false) }
                } else {
                    IconButton { icon: Icon::Mic, size: 18, title: t("call.mute"), onclick: move |_| state.set_muted(true) }
                }
                if deafened {
                    IconButton { icon: Icon::HeadphonesOff, class: "alert", size: 18, title: t("call.undeafen"), onclick: move |_| state.set_deafened(false) }
                } else {
                    IconButton { icon: Icon::Headphones, size: 18, title: t("call.deafen"), onclick: move |_| state.set_deafened(true) }
                }
                IconButton { icon: Icon::Settings, size: 18, title: t("settings.title"), onclick: move |_| state.settings_page.set(Some(SettingsPage::Voice)) }
            }
        }
    }
}

pub fn status_label(status: UserStatus) -> &'static str {
    match status {
        UserStatus::Online => t("status.online"),
        UserStatus::Idle => t("status.idle"),
        UserStatus::Dnd => t("status.dnd"),
        UserStatus::Invisible => t("status.invisible"),
    }
}

#[component]
fn ModalView() -> Element {
    let state = use_context::<AppState>();
    // One component per dialog, so each gets its own hooks and state.
    match *state.modal.read() {
        Some(Modal::PickScreen) => rsx! { call::ScreenPicker {} },
        Some(Modal::Invite) => rsx! { InviteDialog {} },
        Some(Modal::GuildSettings(guild)) => rsx! { GuildSettings { guild } },
        Some(Modal::NewDm) => rsx! { home::PickPeople { channel: None } },
        Some(Modal::AddToDm(channel)) => rsx! { home::PickPeople { channel: Some(channel) } },
        Some(Modal::ConfirmDelete(channel, message)) => rsx! { chat_view::ConfirmDelete { channel, message } },
        Some(Modal::Profile(user)) => rsx! { profile::ProfileDialog { key: "{user}", user } },
        Some(Modal::ConfirmModeration { guild, user, ban }) => rsx! { ConfirmModeration { guild, user, ban } },
        Some(Modal::CreateChannel(guild, category, kind)) => {
            rsx! { channels::CreateChannelDialog { guild, category, kind } }
        }
        Some(Modal::Category(_, Some(category))) => {
            rsx! { super::place_settings::PlaceSettings { place: super::place_settings::Place::Category(category) } }
        }
        Some(Modal::Category(guild, None)) => rsx! { channels::CategoryDialog { guild, existing: None } },
        Some(Modal::ChannelSettings(channel)) => {
            rsx! { super::place_settings::PlaceSettings { place: super::place_settings::Place::Channel(channel) } }
        }
        Some(Modal::SwitchVoice(channel)) => rsx! { call::SwitchVoiceDialog { channel } },
        Some(Modal::JoinVoice(channel)) => rsx! { call::JoinVoiceDialog { channel } },
        Some(Modal::NotifySettings(guild)) => rsx! { channels::NotifyDialog { guild } },
        Some(Modal::ForeignInvite) => rsx! { super::invites::ForeignInviteDialog {} },
        Some(modal) => rsx! { GuildDialog { key: "{modal:?}", modal } },
        None => rsx! {},
    }
}

/// Asks before kicking or banning someone; bans take an optional reason.
#[component]
fn ConfirmModeration(guild: GuildId, user: UserId, ban: bool) -> Element {
    let mut state = use_context::<AppState>();
    let mut reason = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let name = state.username(user);
    let server = state.guild(guild).map(|g| g.name).unwrap_or_default();
    let (title, hint, action) = if ban {
        (t("moderation.ban_title"), t("moderation.ban_hint"), t("menu.ban"))
    } else {
        (t("moderation.kick_title"), t("moderation.kick_hint"), t("menu.kick"))
    };
    let confirm = move |_| {
        let Some(s) = state.session.cloned() else { return };
        if *busy.peek() {
            return;
        }
        busy.set(true);
        let reason = reason.peek().trim().to_owned();
        spawn_forever(async move {
            let result = if ban {
                s.api.ban(guild, user, Some(reason).filter(|r| !r.is_empty())).await
            } else {
                s.api.remove_member(guild, user).await
            };
            super::widgets::set_if_alive(busy, false);
            match result {
                Ok(()) => state.modal.set(None),
                Err(e) => state.report(Err(e.to_string())),
            }
        });
    };

    rsx! {
        div { class: "overlay", onclick: move |_| state.modal.set(None),
            div { class: "dialog", onclick: move |e| e.stop_propagation(),
                div { class: "dialog-header",
                    h2 { "{title}" }
                    IconButton { icon: Icon::X, size: 18, onclick: move |_| state.modal.set(None) }
                }
                p { class: "muted", strong { "{name}" } " – {server}. {hint}" }
                if ban {
                    input {
                        class: "input",
                        value: "{reason}",
                        placeholder: t("moderation.reason"),
                        oninput: move |e| reason.set(e.value()),
                    }
                }
                div { class: "dialog-actions",
                    button { class: "button ghost", onclick: move |_| state.modal.set(None), {t("common.cancel")} }
                    button { class: if *busy.read() { "button danger busy" } else { "button danger" }, onclick: confirm, "{action}" }
                }
            }
        }
    }
}

#[test]
fn members11_only_exact_host_owner() {
    let owner = UserId::new();
    assert!(is_host_owner("Host", owner, owner));
    assert!(!is_host_owner("Host", UserId::new(), owner));
    for name in ["host", "Host ", "Friend", "Host2"] {
        assert!(!is_host_owner(name, owner, owner));
    }
}

#[path = "members_control.rs"]
mod members_control;

fn is_host_owner(username: &str, user: UserId, owner: UserId) -> bool {
    username == "Host" && user == owner
}

#[component]
fn InviteDialog() -> Element {
    let state = use_context::<AppState>();
    let session = state.session.read();
    let (Some(guild), Some(s)) = (*state.guild.read(), session.as_ref()) else {
        return rsx! {};
    };
    if state.guild(guild).is_some_and(|g| is_host_owner(&s.user.username, s.user.id, g.owner_id)) {
        rsx! { members_control::MembersControl { key:"{guild}", guild } }
    } else if state.permissions(guild).allows(sivryn_client_core::protocol::permissions::Permissions::CREATE_INVITE) {
        rsx! { GuildInvite { key:"{guild}" } }
    } else {
        rsx! { div {class:"overlay", onclick:move |_| {let mut modal=state.modal;modal.set(None);},
            div {class:"dialog", {t("m11.fail")} button {class:"button",{t("common.close")}}}
        }}
    }
}

fn can_issue(group: &GuildWithChannels, user: UserId, username: &str, owner: bool, expected: bool) -> bool {
    if group.guild.share_history != expected {
        return false;
    }
    if owner {
        is_host_owner(username, user, group.guild.owner_id)
    } else {
        group.permissions.allows(sivryn_client_core::protocol::permissions::Permissions::CREATE_INVITE)
    }
}

#[test]
fn history12_stale_permission_and_policy() {
    use sivryn_client_core::protocol::permissions::Permissions;
    let owner = UserId::new();
    let peer = UserId::new();
    let mut group:GuildWithChannels=serde_json::from_value(serde_json::json!({
        "guild":{"id":GuildId::new(),"name":"Лес","owner_id":owner,"share_history":true,"created_at":"2026-01-01T00:00:00Z"},"channels":[]
    })).unwrap();
    group.permissions = Permissions::CREATE_INVITE;
    assert!(can_issue(&group, owner, "Host", true, true));
    assert!(!can_issue(&group, owner, "Host", true, false), "changed from private to shared");
    assert!(!can_issue(&group, peer, "Friend", true, true));
    assert!(can_issue(&group, peer, "Friend", false, true));
    group.guild.share_history = false;
    assert!(!can_issue(&group, peer, "Friend", false, true));
    assert!(can_issue(&group, peer, "Friend", false, false));
    group.permissions = Permissions::empty();
    assert!(!can_issue(&group, peer, "Friend", false, false));
}

// Check server policy immediately before the POST. Resolving a stale view must never auto-retry issuance.
async fn check_invite(
    state: AppState,
    s: &crate::session::Session,
    guild: GuildId,
    owner: bool,
    expected: bool,
) -> Result<(), String> {
    let matches =
        |g: &GuildWithChannels| g.guild.id == guild && can_issue(g, s.user.id, &s.user.username, owner, expected);
    let current = || {
        *state.connection.peek() == Connection::Online
            && *state.modal.peek() == Some(Modal::Invite)
            && *state.guild.peek() == Some(guild)
            && state.session.peek().as_ref().is_some_and(|active| std::rc::Rc::ptr_eq(&active.store, &s.store))
            && state.guilds.peek().iter().any(matches)
    };
    if !current() {
        return Err(t("history.changed").into());
    }
    let fresh = s.api.guilds().await.map_err(|_| t("history.unavailable").to_owned())?;
    if !current() {
        return Err(t("history.changed").into());
    }
    if !fresh.iter().any(matches) {
        let _ = state.refresh().await;
        return Err(t("history.changed").into());
    }
    Ok(())
}

// Confirmation belongs to one guild, policy and online period only. No setting is changed here.
#[component]
fn InviteIssue(
    guild: GuildId,
    shared: bool,
    owner: bool,
    busy: bool,
    online: bool,
    issue: EventHandler<()>,
) -> Element {
    let mut state = use_context::<AppState>();
    let mut agreed = use_signal(|| false);
    let disabled = busy || !online;
    rsx! {
        div{class:"history-policy",style:"flex-shrink:0;min-width:0;overflow-wrap:anywhere;",
            if shared {strong{class:"history-shared",{t("history.shared")}} p{{t("history.before")}}}
            else {strong{class:"history-private",{t("history.private")}} p{{t("history.after")}}}
            p{class:"muted",{t("history.live")}}
            if owner {button{class:"button ghost history-settings",disabled:busy,
                onclick:move |_|state.modal.set(Some(Modal::GuildSettings(guild))),{t("history.settings")}}}
        }
        if shared && !*agreed.read() {
            button{class:"button primary history-ack",style:"flex-shrink:0;",disabled,
                onclick:move |_| if !disabled{agreed.set(true);},{t("history.ack")}}
        }else{
            button{class:"button primary history-create",style:"flex-shrink:0;",disabled,
                onclick:move |_|if !disabled && (!shared||*agreed.peek()){agreed.set(false);issue.call(());},
                {if busy {t("common.wait")}else if owner {t("m11.create")}else{t("daily.make")}}}
            if shared {button{class:"button ghost history-cancel",disabled:busy,onclick:move |_|agreed.set(false),{t("common.cancel")}}}
        }
    }
}

#[component]
fn GuildInvite() -> Element {
    let mut state = use_context::<AppState>();
    let mut invite = use_signal(|| None::<String>);
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    let Some(guild) = (*state.guild.read()).and_then(|id| state.guild(id)) else { return rsx! {} };
    let shared = guild.share_history;
    let id = guild.id;
    let online = *state.connection.read() == Connection::Online;
    let make = move |_: ()| {
        if *busy.peek() || invite.peek().is_some() || !online {
            return;
        }
        let (Some(s), Some(guild)) = (state.session.cloned(), *state.guild.peek()) else {
            return;
        };
        if guild != id
            || !state.permissions(guild).allows(sivryn_client_core::protocol::permissions::Permissions::CREATE_INVITE)
        {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn(async move {
            if let Err(message) = check_invite(state, &s, id, false, shared).await {
                busy.set(false);
                error.set(Some(message));
                return;
            }
            match s.api.create_invite(id).await {
                Ok(code) => invite.set(Some(code)),
                Err(e) => super::widgets::set_if_alive(error, Some(e.to_string())),
            }
            super::widgets::set_if_alive(busy, false);
        });
    };
    rsx! {
        div { class: "overlay", onclick: move |_| state.modal.set(None),
            div { class: "dialog", style:"max-width:96%;overflow-y:auto;", onclick: move |e| e.stop_propagation(),
                div { class: "dialog-header",
                    h2 { {t("invite.title")} }
                    IconButton { icon: Icon::X, size: 18, onclick: move |_| state.modal.set(None) }
                }
                p { class: "muted", {t("daily.invite")} }
                if invite.read().is_none(){
                    InviteIssue{key:"{id}-{shared}-{online}",guild:id,shared,owner:false,busy:*busy.read(),online,issue:make}
                } else {
                div { class: "invite-code",
                    match invite.read().clone() {
                        Some(code) => rsx! {
                            span { class: "code", "{code}" }
                            button {
                                class: "button",
                                onclick: move |_| {
                                    if arboard::Clipboard::new().and_then(|mut clip|clip.set_text(code.clone())).is_ok(){state.toast(t("toast.copied"),false);}else{state.toast(t("daily.copy_fail"),true);}
                                },
                                Svg { icon: Icon::Copy, size: 16 }
                                {t("invite.copy")}
                            }
                        },
                        None=>rsx! {},
                    }
                    }
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "form-error", "{err}" }
                }
                div { class: "dialog-actions",
                    button { class: "button primary", onclick: move |_| state.modal.set(None), {t("common.done")} }
                }
            }
        }
    }
}

/// Shows a server just created or joined, at its first text channel.
pub fn open_joined_guild(mut state: AppState, g: GuildWithChannels) {
    let id = g.guild.id;
    state.home.set(false);
    state.guild.set(Some(id));
    state.channel.set(g.channels.iter().find(|c| c.kind == ChannelKind::Text).map(|c| c.id));
    state.update_settings(|s| s.last_guild = Some(id));
    // Keep refreshing even when the dialog that started it is gone.
    spawn_forever(async move { state.report(state.refresh().await) });
}

#[component]
fn GuildDialog(modal: Modal) -> Element {
    let mut state = use_context::<AppState>();
    let mut text = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    let (title, hint, placeholder, action) = match modal {
        Modal::CreateGuild => (t("create.title"), t("create.hint"), t("create.placeholder"), t("create.action")),
        _ => (t("join.title"), t("join.hint"), t("join.placeholder"), t("join.action")),
    };

    // The dialog stays open until the request is done: a task spawned here is
    // cancelled as soon as this component unmounts.
    let mut confirm = move || {
        let Some(s) = state.session.cloned() else { return };
        let value = text.read().trim().to_owned();
        if value.is_empty() || *busy.read() {
            return;
        }
        busy.set(true);
        error.set(None);
        spawn(async move {
            let result = match modal {
                Modal::CreateGuild => {
                    s.api.create_guild(&value, t("channels.default_text"), t("channels.default_voice")).await
                }
                _ => s.api.accept_invite(crate::links::code_from(&value)).await,
            };
            super::widgets::set_if_alive(busy, false);
            match result {
                Ok(g) => {
                    state.modal.set(None);
                    open_joined_guild(state, g);
                }
                Err(e) => super::widgets::set_if_alive(error, Some(e.to_string())),
            }
        });
    };

    rsx! {
        div { class: "overlay", onclick: move |_| state.modal.set(None),
            div { class: "dialog", onclick: move |e| e.stop_propagation(),
                div { class: "dialog-header",
                    h2 { "{title}" }
                    IconButton { icon: Icon::X, size: 18, onclick: move |_| state.modal.set(None) }
                }
                p { class: "muted", "{hint}" }
                input {
                    class: "input",
                    autofocus: "true",
                    value: "{text}",
                    placeholder: "{placeholder}",
                    oninput: move |e| text.set(e.value()),
                    onkeydown: move |e| {
                        if e.key() == Key::Enter {
                            confirm();
                        } else if e.key() == Key::Escape {
                            state.modal.set(None);
                        }
                    },
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "form-error", "{err}" }
                }
                div { class: "dialog-actions",
                    button { class: "button ghost", onclick: move |_| state.modal.set(None), {t("common.cancel")} }
                    button { class: if *busy.read() { "button primary busy" } else { "button primary" }, onclick: move |_| confirm(),
                        if *busy.read() { {t("common.wait")} } else { "{action}" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
fn offline_general(voice: bool) -> Element {
    use sivryn_client_core::protocol::permissions::Permissions;
    let mut state = super::use_initial_state(crate::settings::Settings::default);
    use_context_provider(|| state);
    use_hook(move || {
        let guild = GuildId::new();
        let text = ChannelId::new();
        let room = ChannelId::new();
        let owner = UserId::new();
        let mut group: GuildWithChannels = serde_json::from_value(serde_json::json!({
          "guild":{"id":guild,"name":"Vorkiri","owner_id":owner,"created_at":"2026-01-01T00:00:00Z"},
          "channels":[{"id":text,"guild_id":guild,"name":"general","kind":"text","position":0,"e2ee":true},
            {"id":room,"guild_id":guild,"name":"Voice","kind":"voice","position":1,"e2ee":true}]
        }))
        .unwrap();
        group.permissions = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::ATTACH_FILES;
        if voice {
            group.permissions |= Permissions::CREATE_INVITE;
            group.channel_permissions.insert(room, Permissions::CONNECT | Permissions::VIEW_CHANNEL);
        }
        state.guilds.set(vec![group]);
        state.unread.write().insert(room, 2);
        assert_eq!(state.next_unread(), Some(room));
        state.mutes.write().insert(room, None);
        assert_eq!(state.next_unread(), None);
        state.mutes.write().remove(&room);
        state.open_channel(room);
        assert_eq!(state.unread_count(room), 2, "hidden voice chat must not be acknowledged");
        state.unread.write().clear();
        state.guild.set(Some(guild));
        state.channel.set(Some(text));
        state.connection.set(Connection::Online);
        state.groups_ready.write().insert(text);
        for (id, name) in [(owner, "Host"), (UserId::new(), "Friend")] {
            let member: super::GuildMember = serde_json::from_value(
                serde_json::json!({"user":{"id":id,"username":name,"created_at":"2026-01-01T00:00:00Z"}}),
            )
            .unwrap();
            state.members.write().entry(guild).or_default().push(member);
            state.users.write().insert(id, name.into());
            state.online.write().insert(id, UserStatus::Online);
        }
    });
    rsx! {div{class:"root theme-dark",style{{super::STYLE}} style{":root {{font-size:16px;}}"} Shell{}}}
}

#[cfg(test)]
fn history12_fixture((shared, owner): (bool, bool)) -> Element {
    use sivryn_client_core::protocol::permissions::Permissions;
    let mut state = super::use_initial_state(crate::settings::Settings::default);
    use_context_provider(|| state);
    use_hook(move || {
        let id = GuildId::new();
        let mut group: GuildWithChannels=serde_json::from_value(serde_json::json!({
          "guild":{"id":id,"name":"Лес","owner_id":UserId::new(),"share_history":shared,"created_at":"2026-01-01T00:00:00Z"},"channels":[]
        })).unwrap();
        group.permissions = Permissions::VIEW_CHANNEL | Permissions::CREATE_INVITE;
        state.guilds.set(vec![group]);
        state.guild.set(Some(id));
        state.connection.set(Connection::Online);
    });
    let guild = state.guild.read().unwrap();
    rsx! {div { class:"root theme-dark",if owner { members_control::MembersControl{guild} } else {GuildInvite {}} }}
}
#[test]
fn history12_policy_before_issuing() {
    use dioxus_native::prelude::dioxus_core::VirtualDom;
    super::register_fonts();
    for (shared, owner) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut doc = dioxus_native::DioxusDocument::new(
            VirtualDom::new_with_props(history12_fixture, (shared, owner)),
            Default::default(),
        );
        let mut vp = doc.inner.get_viewport();
        vp.window_size = (360, 480);
        doc.inner.set_viewport(vp);
        doc.inner.add_user_agent_stylesheet(super::STYLE);
        doc.inner.add_user_agent_stylesheet(":root {font-size:18px;}");
        doc.initial_build();
        doc.inner.resolve(0.0);
        let has = |s: &str| doc.inner.query_selector(s).unwrap().is_some();
        assert!(has(".history-policy"), "no visibility notice before issuing");
        assert_eq!(has(".history-shared"), shared);
        assert_eq!(has(".history-private"), !shared);
        assert_eq!(has(".history-ack"), shared);
        assert_eq!(has(".history-create"), !shared);
        assert_eq!(has(".history-settings"), owner);
        for selector in [".dialog", ".history-policy", if shared { ".history-ack" } else { ".history-create" }] {
            let id = doc.inner.query_selector(selector).unwrap().unwrap();
            let sz = doc.inner.get_node(id).unwrap().final_layout.size;
            assert!(sz.width > 0. && sz.width <= 360. && sz.height >= 18., "{selector}: {sz:?}");
        }
    }
}

#[test]
fn night_general_before_call() {
    use dioxus_native::prelude::dioxus_core::VirtualDom;
    super::register_fonts();
    for (size, allowed) in [((1280, 800), true), ((900, 560), true), ((900, 560), false)] {
        let mut doc = dioxus_native::DioxusDocument::new(
            VirtualDom::new_with_props(offline_general, allowed),
            Default::default(),
        );
        let mut vp = doc.inner.get_viewport();
        vp.window_size = size;
        doc.inner.set_viewport(vp);
        doc.inner.add_user_agent_stylesheet(super::STYLE);
        doc.inner.add_user_agent_stylesheet(":root { font-size: 18px; }");
        doc.initial_build();
        doc.inner.resolve(0.0);
        let element = |s: &str| doc.inner.query_selector(s).unwrap();
        let rect = |sel: &str| {
            doc.inner.get_node(element(sel).unwrap_or_else(|| panic!("missing {sel}"))).unwrap().final_layout.size
        };
        assert!(rect(".lobby-bar .my-profile").width >= 34.);
        assert!(element(".composer").is_some());
        assert!(element(".night-lobby").is_some(), "#general must show Night Line before any call");
        assert!(element(".night-mixer").is_none());
        assert!(element(".sidebar-wrap").is_some(), "#general must start with the channel list pinned");
        assert!(rect(".rail").width >= 48. && rect(".sidebar-wrap").width >= 200.);
        assert!(element(".lobby-menu").is_none() && rect(".lobby-mic").height >= 32.);
        let side = doc.inner.get_node(element(".sidebar-wrap").unwrap()).unwrap();
        let content = side.text_content();
        assert!(content.contains("general") && content.contains("Voice"), "{content}");
        let left = side.absolute_position(0., 0.).x + side.final_layout.size.width;
        for sel in [".composer", ".lobby-bar .my-profile", ".lobby-mic", ".members-toggle"] {
            let node = doc.inner.get_node(element(sel).unwrap()).unwrap();
            let x = node.absolute_position(0., 0.).x;
            assert!(x >= left - 1. && x + rect(sel).width <= size.0 as f32 + 1., "{sel} at {x}, {size:?}");
        }
        assert!(rect(".members-toggle").width >= 28., "members unavailable at {size:?}");
        assert_eq!(element(".lobby-invite").is_some(), allowed);
        assert_eq!(element(".lobby-join").is_some(), allowed);
        if allowed {
            assert!(rect(".lobby-join").width >= 120.);
        }
        eprintln!("{size:?} voice={allowed} messages={:?} composer={:?}", rect(".messages"), rect(".composer"));
        assert!(rect(".composer").width > (size.0 as f32 - left) * 0.9 && rect(".messages").height >= 270.);
    }
}
