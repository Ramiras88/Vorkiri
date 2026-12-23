//! Right-click menus. Items carry a [`MenuAction`] (plain data) that
//! [`run`] carries out, so a menu keeps working even after the component that
//! opened it is gone.

use dioxus_native::prelude::dioxus_core::spawn_forever;
use dioxus_native::prelude::*;
use sivryn_client_core::protocol::api::UpdateMeRequest;
use sivryn_client_core::protocol::model::{Attachment, ChannelKind, UserStatus};
use sivryn_client_core::protocol::permissions::Permissions;
use sivryn_client_core::protocol::{CategoryId, ChannelId, GuildId, MessageId, RoleId, UserId};

use super::icons::{Icon, Svg};
use super::widgets::Slider;
use super::{AppState, Modal};
use crate::i18n::t;
use crate::messages::ChatMessage;

#[derive(Clone, Debug, PartialEq)]
pub enum MenuAction {
    Reply(ChannelId, MessageId),
    Edit(ChannelId, MessageId),
    Delete(ChannelId, MessageId),
    React(ChannelId, MessageId),
    QuickReact(ChannelId, MessageId, String),
    Copy(String),
    OpenLink(String),
    Profile(UserId),
    Message(UserId),
    AddFriend(String),
    AcceptFriend(UserId),
    RemoveFriend(UserId),
    Block(UserId),
    Unblock(UserId),
    Kick(GuildId, UserId),
    Ban(GuildId, UserId),
    Disconnect(ChannelId, UserId),
    ToggleLocalMute(String),
    GuildSettings(GuildId),
    Invite(GuildId),
    LeaveGuild(GuildId),
    MarkRead(ChannelId),
    AddToDm(ChannelId),
    LeaveDm(ChannelId),
    Call(ChannelId),
    CreateChannel(GuildId, Option<CategoryId>, ChannelKind),
    CreateCategory(GuildId),
    EditCategory(CategoryId),
    ToggleCategory(CategoryId),
    ChannelSettings(ChannelId),
    OpenVoiceChat(ChannelId),
    /// Mute for this many minutes; `None` until unmuted.
    Mute(ChannelId, Option<i64>),
    Unmute(ChannelId),
    MarkGuildRead(GuildId),
    NotifySettings(GuildId),
    SetStatus(UserStatus),
    EditProfile,
    CopyImage(Attachment),
    SaveFile(Attachment),
    /// Give (`true`) or take a role.
    SetRole(GuildId, UserId, RoleId, bool),
    /// Move someone to another voice channel.
    MoveToVoice(GuildId, UserId, ChannelId),
    /// Cut, copy, paste or select all in a text input.
    EditText(blitz_dom::input_editing::Edit),
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuItem {
    Action {
        label: String,
        icon: Option<Icon>,
        danger: bool,
        action: MenuAction,
    },
    Check {
        label: String,
        checked: bool,
        action: MenuAction,
    },
    /// Per-source gain, with a separate mute and a reset to unity.
    Volume {
        label: String,
        key: String,
    },
    /// A row of quick reactions.
    Reactions {
        channel: ChannelId,
        message: MessageId,
    },
    /// A status choice with its colored dot.
    Status {
        label: String,
        status: UserStatus,
        current: bool,
    },
    /// Opens more items to the side on hover.
    Submenu {
        label: String,
        icon: Option<Icon>,
        items: Vec<MenuItem>,
    },
    Separator,
}

impl MenuItem {
    pub fn action(label: &str, icon: Icon, action: MenuAction) -> Self {
        MenuItem::Action { label: label.into(), icon: Some(icon), danger: false, action }
    }

    pub fn danger(label: &str, icon: Icon, action: MenuAction) -> Self {
        MenuItem::Action { label: label.into(), icon: Some(icon), danger: true, action }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextMenu {
    pub x: f64,
    pub y: f64,
    pub items: Vec<MenuItem>,
}

/// Where a right click happened, or `None` for other buttons.
pub fn right_click(e: &MouseEvent) -> Option<(f64, f64)> {
    use dioxus_native::prelude::dioxus_elements::input_data::MouseButton;
    if e.trigger_button() != Some(MouseButton::Secondary) {
        return None;
    }
    let p = e.client_coordinates();
    Some((p.x, p.y))
}

pub fn open(mut state: AppState, x: f64, y: f64, items: Vec<MenuItem>) {
    // Drop separators at the ends and doubled ones left by missing items.
    let mut cleaned: Vec<MenuItem> = Vec::new();
    for item in items {
        if item == MenuItem::Separator && cleaned.last().is_none_or(|l| *l == MenuItem::Separator) {
            continue;
        }
        cleaned.push(item);
    }
    if cleaned.last() == Some(&MenuItem::Separator) {
        cleaned.pop();
    }
    if !cleaned.is_empty() {
        state.menu.set(Some(ContextMenu { x, y, items: cleaned }));
    }
}

/// Menu for a message.
pub fn message_items(
    state: AppState,
    channel: ChannelId,
    msg: &ChatMessage,
    selected_link: Option<String>,
) -> Vec<MenuItem> {
    let me = state.me();
    let mine = Some(msg.author) == me;
    let can_moderate =
        state.guild_of(channel).is_some() && state.channel_permissions(channel).allows(Permissions::MANAGE_MESSAGES);
    let mut items = vec![MenuItem::Reactions { channel, message: msg.id }];
    items.push(MenuItem::action(t("menu.add_reaction"), Icon::Smile, MenuAction::React(channel, msg.id)));
    if !mine {
        items.push(MenuItem::action(t("menu.reply"), Icon::Reply, MenuAction::Reply(channel, msg.id)));
    }
    if mine && msg.content.is_some() {
        items.push(MenuItem::action(t("menu.edit"), Icon::Pencil, MenuAction::Edit(channel, msg.id)));
    }
    if let Some(selected) = blitz_dom::text_selection::selected() {
        items.push(MenuItem::action(t("menu.copy_selection"), Icon::Copy, MenuAction::Copy(selected)));
    }
    if let Some(body) = msg.body().filter(|b| !b.is_empty()) {
        items.push(MenuItem::action(t("menu.copy_text"), Icon::Copy, MenuAction::Copy(body.to_owned())));
    }
    if let Some(link) = selected_link {
        items.push(MenuItem::action(t("menu.open_link"), Icon::External, MenuAction::OpenLink(link.clone())));
        items.push(MenuItem::action(t("menu.copy_link"), Icon::Link, MenuAction::Copy(link)));
    }
    items.push(MenuItem::Separator);
    items.push(MenuItem::action(t("menu.profile"), Icon::User, MenuAction::Profile(msg.author)));
    if mine || can_moderate {
        items.push(MenuItem::Separator);
        items.push(MenuItem::danger(t("menu.delete"), Icon::Trash, MenuAction::Delete(channel, msg.id)));
    }
    items
}

/// The roles someone can be given or have taken: those below my own highest
/// role, with `MANAGE_ROLES`.
fn role_submenu(state: AppState, guild: GuildId, user: UserId) -> Option<MenuItem> {
    if !state.permissions(guild).allows(Permissions::MANAGE_ROLES) {
        return None;
    }
    let has = state.member_roles(guild, user);
    let roles: Vec<MenuItem> = state
        .roles(guild)
        .into_iter()
        .filter(|r| !r.is_everyone && state.outranks(guild, r.position))
        .map(|r| MenuItem::Check {
            label: r.name.clone(),
            checked: has.contains(&r.id),
            action: MenuAction::SetRole(guild, user, r.id, !has.contains(&r.id)),
        })
        .collect();
    (!roles.is_empty()).then(|| MenuItem::Submenu {
        label: t("roles.title").into(),
        icon: Some(Icon::Shield),
        items: roles,
    })
}

/// Menu for a user. `guild` adds moderation; `voice` adds call controls.
pub fn user_items(state: AppState, user: UserId, guild: Option<GuildId>, voice: Option<ChannelId>) -> Vec<MenuItem> {
    let Some(me) = state.me() else { return Vec::new() };
    if user == me {
        // Your own roles can be given and taken like anyone's.
        let mut items = vec![MenuItem::action(t("menu.profile"), Icon::User, MenuAction::Profile(user))];
        if let Some(roles) = guild.and_then(|g| role_submenu(state, g, user)) {
            items.push(MenuItem::Separator);
            items.push(roles);
        }
        return items;
    }
    let name = state.username(user);
    let friends = state.friends.read();
    let is_friend = friends.friends.iter().any(|f| f.id == user);
    let blocked = friends.blocked.iter().any(|f| f.id == user);
    let pending = friends.outgoing.iter().any(|f| f.id == user);
    let incoming = friends.incoming.iter().any(|f| f.id == user);
    drop(friends);

    let mut items = vec![
        MenuItem::action(t("menu.profile"), Icon::User, MenuAction::Profile(user)),
        MenuItem::action(t("menu.message"), Icon::Message, MenuAction::Message(user)),
    ];
    if is_friend {
        items.push(MenuItem::action(t("menu.remove_friend"), Icon::UserMinus, MenuAction::RemoveFriend(user)));
    } else if incoming {
        items.push(MenuItem::action(t("friends.accept"), Icon::Check, MenuAction::AcceptFriend(user)));
    } else if !blocked && !pending {
        items.push(MenuItem::action(t("menu.add_friend"), Icon::UserPlus, MenuAction::AddFriend(name)));
    }
    if voice.is_some() {
        let key = user.to_string();
        let muted = state.settings.read().muted_users.contains(&key);
        items.push(MenuItem::Separator);
        items.push(MenuItem::Volume { label: t("call.user_volume").into(), key: key.clone() });
        items.push(MenuItem::Check {
            label: t("menu.mute_user").into(),
            checked: muted,
            action: MenuAction::ToggleLocalMute(key),
        });
    }
    if let Some(guild) = guild {
        let perms = state.permissions(guild);
        let owner = state.guild(guild).map(|g| g.owner_id);
        let target_is_owner = owner == Some(user);
        if let Some(roles) = role_submenu(state, guild, user) {
            items.push(MenuItem::Separator);
            items.push(roles);
        }
        let mut moderation = Vec::new();
        if let Some(channel) = voice.filter(|_| perms.allows(Permissions::MOVE_MEMBERS)) {
            let targets: Vec<MenuItem> = state
                .guilds
                .read()
                .iter()
                .filter(|g| g.guild.id == guild)
                .flat_map(|g| g.channels.iter())
                .filter(|c| c.kind == ChannelKind::Voice && c.id != channel)
                .map(|c| MenuItem::Action {
                    label: c.name.clone(),
                    icon: Some(Icon::Volume),
                    danger: false,
                    action: MenuAction::MoveToVoice(guild, user, c.id),
                })
                .collect();
            if !targets.is_empty() {
                moderation.push(MenuItem::Submenu {
                    label: t("menu.move_to").into(),
                    icon: Some(Icon::Volume),
                    items: targets,
                });
            }
            moderation.push(MenuItem::danger(
                t("menu.disconnect"),
                Icon::PhoneOff,
                MenuAction::Disconnect(channel, user),
            ));
        }
        let outranked = target_is_owner || !state.outranks(guild, state.top_position(guild, user));
        if !outranked && perms.allows(Permissions::KICK_MEMBERS) {
            moderation.push(MenuItem::danger(t("menu.kick"), Icon::UserMinus, MenuAction::Kick(guild, user)));
        }
        if !outranked && perms.allows(Permissions::BAN_MEMBERS) {
            moderation.push(MenuItem::danger(t("menu.ban"), Icon::Ban, MenuAction::Ban(guild, user)));
        }
        if !moderation.is_empty() {
            items.push(MenuItem::Separator);
            items.extend(moderation);
        }
    }
    items.push(MenuItem::Separator);
    if blocked {
        items.push(MenuItem::action(t("menu.unblock"), Icon::Ban, MenuAction::Unblock(user)));
    } else {
        items.push(MenuItem::danger(t("menu.block"), Icon::Ban, MenuAction::Block(user)));
    }
    items
}

pub fn guild_items(state: AppState, guild: GuildId) -> Vec<MenuItem> {
    let perms = state.permissions(guild);
    let mine = state.guild(guild).is_some_and(|g| Some(g.owner_id) == state.me());
    let mut items = Vec::new();
    if state.guild_unread(guild) > 0 {
        items.push(MenuItem::action(t("menu.mark_guild_read"), Icon::Check, MenuAction::MarkGuildRead(guild)));
        items.push(MenuItem::Separator);
    }
    if perms.allows(Permissions::CREATE_INVITE) {
        items.push(MenuItem::action(t("shell.invite"), Icon::UserPlus, MenuAction::Invite(guild)));
    }
    items.push(MenuItem::action(t("notify.settings"), Icon::Bell, MenuAction::NotifySettings(guild)));
    if perms.allows(Permissions::MANAGE_GUILD)
        || perms.allows(Permissions::BAN_MEMBERS)
        || perms.allows(Permissions::MANAGE_ROLES)
    {
        items.push(MenuItem::action(t("guild.settings"), Icon::Settings, MenuAction::GuildSettings(guild)));
    }
    if !mine {
        items.push(MenuItem::Separator);
        items.push(MenuItem::danger(t("guild.leave"), Icon::LogOut, MenuAction::LeaveGuild(guild)));
    }
    items
}

/// "Mute for 15 minutes" … "until I turn it back on".
fn mute_items(channel: ChannelId) -> Vec<MenuItem> {
    let durations: [(&str, Option<i64>); 6] = [
        ("mute.minutes_15", Some(15)),
        ("mute.hour_1", Some(60)),
        ("mute.hours_3", Some(180)),
        ("mute.hours_8", Some(480)),
        ("mute.hours_24", Some(1440)),
        ("mute.forever", None),
    ];
    durations
        .into_iter()
        .map(|(key, minutes)| MenuItem::Action {
            label: t(key).into(),
            icon: None,
            danger: false,
            action: MenuAction::Mute(channel, minutes),
        })
        .collect()
}

pub fn channel_items(state: AppState, channel: ChannelId) -> Vec<MenuItem> {
    let mut items = Vec::new();
    if state.unread.read().contains_key(&channel) {
        items.push(MenuItem::action(t("menu.mark_read"), Icon::Check, MenuAction::MarkRead(channel)));
    }
    if state.is_muted(channel) {
        items.push(MenuItem::action(t("mute.unmute"), Icon::Bell, MenuAction::Unmute(channel)));
    } else {
        items.push(MenuItem::Submenu {
            label: t("mute.mute").into(),
            icon: Some(Icon::BellOff),
            items: mute_items(channel),
        });
    }
    if let Some(info) = state.find_channel(channel)
        && let Some(guild) = info.guild_id
    {
        if info.kind == ChannelKind::Voice {
            items.push(MenuItem::action(t("channels.open_chat"), Icon::Message, MenuAction::OpenVoiceChat(channel)));
        }
        if state.permissions(guild).allows(Permissions::MANAGE_CHANNELS) {
            items.push(MenuItem::Separator);
            items.push(MenuItem::action(t("channels.settings"), Icon::Settings, MenuAction::ChannelSettings(channel)));
        }
    }
    if let Some(dm) = state.dm(channel) {
        items.push(MenuItem::action(t("call.start"), Icon::Phone, MenuAction::Call(channel)));
        items.push(MenuItem::action(t("dm.add_people"), Icon::UserPlus, MenuAction::AddToDm(channel)));
        if dm.channel.kind == sivryn_client_core::protocol::model::ChannelKind::Group {
            items.push(MenuItem::Separator);
            items.push(MenuItem::danger(t("dm.leave"), Icon::LogOut, MenuAction::LeaveDm(channel)));
        }
    }
    items
}

/// Your status choices plus "edit profile" (the mini profile's menu).
pub fn status_items(state: AppState) -> Vec<MenuItem> {
    let current = *state.my_status.read();
    let mut items: Vec<MenuItem> = [UserStatus::Online, UserStatus::Idle, UserStatus::Dnd, UserStatus::Invisible]
        .into_iter()
        .map(|status| MenuItem::Status {
            label: super::shell::status_label(status).into(),
            status,
            current: status == current,
        })
        .collect();
    items.push(MenuItem::Separator);
    items.push(MenuItem::action(t("profile.edit"), Icon::Pencil, MenuAction::EditProfile));
    if let Some(me) = state.me() {
        items.push(MenuItem::action(t("menu.profile"), Icon::User, MenuAction::Profile(me)));
    }
    items
}

/// Copying or saving an image in a message.
/// Cut, Copy, Paste and Select all for the text input under a right click.
pub fn text_input_items() -> Vec<MenuItem> {
    use blitz_dom::input_editing::{Edit, context};
    let selected = context().unwrap_or(false);
    let clipboard = arboard::Clipboard::new().and_then(|mut c| c.get_text()).is_ok_and(|t| !t.is_empty());
    let mut items = Vec::new();
    if selected {
        items.push(MenuItem::action(t("menu.cut"), Icon::Scissors, MenuAction::EditText(Edit::Cut)));
        items.push(MenuItem::action(t("menu.copy"), Icon::Copy, MenuAction::EditText(Edit::Copy)));
    }
    if clipboard || super::paste::available() {
        items.push(MenuItem::action(t("menu.paste"), Icon::Clipboard, MenuAction::EditText(Edit::Paste)));
    }
    items.push(MenuItem::action(t("menu.select_all"), Icon::Check, MenuAction::EditText(Edit::SelectAll)));
    items
}

pub fn image_items(attachment: &Attachment) -> Vec<MenuItem> {
    vec![
        MenuItem::action(t("media.copy_image"), Icon::Copy, MenuAction::CopyImage(attachment.clone())),
        MenuItem::action(t("media.download"), Icon::Download, MenuAction::SaveFile(attachment.clone())),
    ]
}

/// Puts an image on the clipboard (as a picture, not a file).
pub fn copy_image(rgba: &sivryn_media::RgbaFrame) -> Result<(), String> {
    let image = arboard::ImageData {
        width: rgba.width as usize,
        height: rgba.height as usize,
        bytes: std::borrow::Cow::Borrowed(&rgba.data),
    };
    arboard::Clipboard::new().and_then(|mut c| c.set_image(image)).map_err(|e| e.to_string())
}

pub fn copy_to_clipboard(text: &str) {
    match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_owned())) {
        Ok(()) => {}
        Err(e) => tracing::warn!(error = %e, "clipboard unavailable"),
    }
}

/// Carries out a menu action.
/// Runs a task that outlives the menu.
fn bg(f: impl std::future::Future<Output = ()> + 'static) {
    spawn_forever(f);
}

#[cfg(test)]
thread_local! {
    // Observe real view dispatch without a logged-in session, OS picker or clipboard.
    pub(super) static VIEWER_ACTION:std::cell::RefCell<Option<MenuAction>>=const {std::cell::RefCell::new(None)};
}

pub fn run(mut state: AppState, action: MenuAction) {
    state.menu.set(None);
    #[cfg(test)]
    if matches!(&action, MenuAction::CopyImage(_) | MenuAction::SaveFile(_)) && state.session.peek().is_none() {
        VIEWER_ACTION.with(|slot| *slot.borrow_mut() = Some(action));
        return;
    }
    let Some(s) = state.session.cloned() else { return };
    let done = move |result: Result<(), String>| state.report(result);
    match action {
        MenuAction::Reply(channel, message) => {
            let mut c = state.composer.write();
            let composer = c.entry(channel).or_default();
            composer.editing = None;
            composer.reply_to = Some(message);
        }
        MenuAction::Edit(channel, message) => super::chat_view::start_edit(state, channel, message),
        MenuAction::Delete(channel, message) => state.modal.set(Some(Modal::ConfirmDelete(channel, message))),
        MenuAction::React(channel, message) => super::emoji_picker::open_for_reaction(state, channel, message),
        MenuAction::QuickReact(channel, message, emoji) => {
            super::chat_view::toggle_reaction(state, channel, message, emoji)
        }
        MenuAction::EditText(edit) => {
            blitz_dom::input_editing::request(edit);
            blitz_shell::canvas_frames::request_frame();
        }
        MenuAction::Copy(text) => {
            copy_to_clipboard(&text);
            state.toast(t("toast.copied"), false);
        }
        MenuAction::OpenLink(url) => crate::files::open_link(&url),
        MenuAction::Profile(user) => state.modal.set(Some(Modal::Profile(user))),
        MenuAction::Message(user) => state.message_users(vec![user]),
        MenuAction::AddFriend(name) => bg(async move {
            match s.api.send_friend_request(&name).await {
                Ok(()) => state.toast(t("friends.request_sent"), false),
                Err(e) => done(Err(e.to_string())),
            }
        }),
        MenuAction::AcceptFriend(user) => {
            bg(async move { done(s.api.accept_friend(user).await.map_err(|e| e.to_string())) })
        }
        MenuAction::RemoveFriend(user) => {
            bg(async move { done(s.api.remove_friend(user).await.map_err(|e| e.to_string())) })
        }
        MenuAction::Block(user) => bg(async move { done(s.api.block(user).await.map_err(|e| e.to_string())) }),
        MenuAction::Unblock(user) => bg(async move { done(s.api.unblock(user).await.map_err(|e| e.to_string())) }),
        MenuAction::Kick(guild, user) => state.modal.set(Some(Modal::ConfirmModeration { guild, user, ban: false })),
        MenuAction::Ban(guild, user) => state.modal.set(Some(Modal::ConfirmModeration { guild, user, ban: true })),
        MenuAction::Disconnect(channel, user) => {
            bg(async move { done(s.api.disconnect_voice(channel, user).await.map_err(|e| e.to_string())) })
        }
        MenuAction::ToggleLocalMute(key) => state.update_settings(|st| {
            if !st.muted_users.remove(&key) {
                st.muted_users.insert(key);
            }
        }),
        MenuAction::GuildSettings(guild) => state.modal.set(Some(Modal::GuildSettings(guild))),
        MenuAction::Invite(guild) => {
            state.guild.set(Some(guild));
            state.modal.set(Some(Modal::Invite));
        }
        MenuAction::LeaveGuild(guild) => {
            bg(async move {
                done(s.api.remove_member(guild, s.user.id).await.map_err(|e| e.to_string()));
                done(state.refresh().await);
            });
        }
        MenuAction::MarkRead(channel) => {
            state.unread.write().remove(&channel);
        }
        MenuAction::AddToDm(channel) => state.modal.set(Some(Modal::AddToDm(channel))),
        MenuAction::LeaveDm(channel) => bg(async move {
            done(s.api.leave_dm(channel).await.map_err(|e| e.to_string()));
            if *state.channel.peek() == Some(channel) {
                state.open_home();
            }
            done(state.refresh_dms().await);
        }),
        MenuAction::CreateChannel(guild, category, kind) => {
            state.modal.set(Some(Modal::CreateChannel(guild, category, kind)))
        }
        MenuAction::CreateCategory(guild) => state.modal.set(Some(Modal::Category(guild, None))),
        MenuAction::EditCategory(category) => {
            let guild =
                state.guilds.peek().iter().find(|g| g.categories.iter().any(|c| c.id == category)).map(|g| g.guild.id);
            if let Some(guild) = guild {
                state.modal.set(Some(Modal::Category(guild, Some(category))));
            }
        }
        MenuAction::ToggleCategory(category) => state.update_settings(|st| {
            if !st.collapsed_categories.remove(&category) {
                st.collapsed_categories.insert(category);
            }
        }),
        MenuAction::ChannelSettings(channel) => state.modal.set(Some(Modal::ChannelSettings(channel))),
        MenuAction::OpenVoiceChat(channel) => {
            // Opening the chat shows the call it belongs to, without joining.
            state.home.set(false);
            if let Some(g) = state.guild_of(channel) {
                state.guild.set(Some(g));
            }
            state.channel.set(Some(channel));
            state.voice_chat.set(true);
            state.mark_read(channel);
        }
        MenuAction::Mute(channel, minutes) => {
            let until = minutes.map(|m| chrono::Utc::now() + chrono::Duration::minutes(m));
            state.mutes.write().insert(channel, until);
            bg(async move { done(s.api.mute(channel, until).await.map_err(|e| e.to_string())) })
        }
        MenuAction::Unmute(channel) => {
            state.mutes.write().remove(&channel);
            bg(async move { done(s.api.unmute(channel).await.map_err(|e| e.to_string())) })
        }
        MenuAction::MarkGuildRead(guild) => {
            let channels: Vec<ChannelId> = state
                .guilds
                .peek()
                .iter()
                .filter(|g| g.guild.id == guild)
                .flat_map(|g| g.channels.iter().map(|c| c.id))
                .filter(|c| state.unread.peek().contains_key(c))
                .collect();
            for channel in channels {
                state.mark_read(channel);
            }
        }
        MenuAction::NotifySettings(guild) => state.modal.set(Some(Modal::NotifySettings(guild))),
        MenuAction::SetStatus(status) => {
            state.my_status.set(status);
            bg(async move {
                let req = UpdateMeRequest { status: Some(status), ..Default::default() };
                done(s.api.update_me(&req).await.map(|_| ()).map_err(|e| e.to_string()))
            })
        }
        MenuAction::EditProfile => state.settings_page.set(Some(super::SettingsPage::Account)),
        MenuAction::CopyImage(attachment) => bg(async move {
            let result = match crate::files::fetch(&s, &attachment).await {
                Ok(bytes) => tokio::task::spawn_blocking(move || {
                    let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?.to_rgba8();
                    let (width, height) = img.dimensions();
                    copy_image(&sivryn_media::RgbaFrame { width, height, data: img.into_raw() })
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r),
                Err(e) => Err(e),
            };
            match result {
                Ok(()) => state.toast(t("toast.image_copied"), false),
                Err(e) => done(Err(e)),
            }
        }),
        MenuAction::SaveFile(attachment) => bg(async move {
            match crate::files::fetch(&s, &attachment).await {
                Ok(bytes) => match crate::files::save_as(&attachment.name, bytes).await {
                    Ok(true) => state.toast(t("media.saved"), false),
                    Ok(false) => {}
                    Err(e) => done(Err(e)),
                },
                Err(e) => done(Err(e)),
            }
        }),
        MenuAction::Call(channel) => {
            state.open_channel(channel);
            super::call::start(state, channel, false);
        }
        MenuAction::SetRole(guild, user, role, add) => bg(async move {
            done(s.api.set_member_role(guild, user, role, add).await.map_err(|e| e.to_string()));
            done(state.refresh().await);
        }),
        MenuAction::MoveToVoice(guild, user, channel) => bg(async move {
            done(s.api.move_voice_member(guild, user, channel).await.map_err(|e| e.to_string()));
        }),
    }
}

#[component]
pub fn ContextMenuView() -> Element {
    let mut state = use_context::<AppState>();
    // The open submenu's row; reset whenever another menu opens.
    let mut open_sub = use_signal(|| None::<usize>);
    let opened = state.menu.read().as_ref().map(|m| (m.x, m.y));
    let mut last = use_signal(|| opened);
    if *last.peek() != opened {
        last.set(opened);
        open_sub.set(None);
    }
    let Some(menu) = state.menu.read().clone() else { return rsx! {} };
    // Keep the menu on screen: open leftwards/upwards near the edges.
    let row_height = |i: &MenuItem| match i {
        MenuItem::Separator => 9.0,
        MenuItem::Volume { .. } => 58.0,
        MenuItem::Reactions { .. } => 45.0,
        _ => 32.0,
    };
    let height: f64 = menu.items.iter().map(row_height).sum::<f64>() + 14.0;
    let (mut x, mut y) = (menu.x, menu.y);
    if let Some((w, h)) = crate::window::client_size() {
        if x + 226.0 > w {
            x = (x - 222.0).max(4.0);
        }
        if y + height > h {
            y = (h - height - 6.0).max(4.0);
        }
    }
    let (x, y) = (x.max(4.0), y.max(4.0));
    let style = format!("left: {x}px; top: {y}px;");
    // The open submenu: its items and where it goes (beside its row).
    let sub = open_sub.read().and_then(|i| match menu.items.get(i) {
        Some(MenuItem::Submenu { items, .. }) => {
            let top = y + 7.0 + menu.items[..i].iter().map(row_height).sum::<f64>();
            Some((items.clone(), top))
        }
        _ => None,
    });
    let sub_style = sub.as_ref().map(|(items, top)| {
        let h: f64 = items.iter().map(row_height).sum::<f64>() + 14.0;
        let (w, wh) = crate::window::client_size().unwrap_or((1280.0, 800.0));
        let left = if x + 222.0 + 226.0 > w { x - 222.0 } else { x + 218.0 };
        let top = top.min(wh - h - 6.0).max(4.0);
        format!("left: {left}px; top: {top}px;")
    });

    rsx! {
        div { class: "menu-backdrop",
            onmousedown: move |_| state.menu.set(None),
        }
        div { class: "context-menu", style: "{style}",
            onmousedown: move |e| e.stop_propagation(),
            for (i, item) in menu.items.into_iter().enumerate() {
                div {
                    key: "{i}",
                    // `mousemove` rather than `mouseenter`, which Blitz doesn't send reliably.
                    onmousemove: move |_| {
                        if *open_sub.peek() != Some(i) {
                            open_sub.set(Some(i));
                        }
                    },
                    onclick: move |_| open_sub.set(Some(i)),
                    MenuRow { item, open: *open_sub.read() == Some(i) }
                }
            }
        }
        if let (Some((items, _)), Some(style)) = (sub, sub_style) {
            div { class: "context-menu", style: "{style}",
                onmousedown: move |e| e.stop_propagation(),
                for (i, item) in items.into_iter().enumerate() {
                    MenuRow { key: "{i}", item, open: false }
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn participant_volume_menu_has_five_percent_steps_and_reset() {
    use dioxus_native::prelude::dioxus_core::{Mutation, VirtualDom};

    fn row(key: String) -> Element {
        let state = super::use_initial_state(crate::settings::Settings::default);
        use_context_provider(|| state);
        let item = MenuItem::Volume { label: "Громкость собеседника".into(), key };
        rsx! {
            div { class: "root theme-dark",
                div { class: "context-menu", MenuRow { item, open: false } }
            }
        }
    }

    super::register_fonts();
    for (key, slots) in [("B", 61), ("B:screen", 41)] {
        let mut dom = VirtualDom::new_with_props(row, key.to_string());
        let edits = dom.rebuild_to_vec().edits;
        let count = |event: &str| {
            edits.iter().filter(|e| matches!(e, Mutation::NewEventListener { name, .. } if name == event)).count()
        };
        assert_eq!(count("mousedown"), slots, "slider hit zones for {key}");
        assert_eq!(count("click"), 1, "reset to 100% for {key}");

        let mut doc =
            dioxus_native::DioxusDocument::new(VirtualDom::new_with_props(row, key.to_string()), Default::default());
        let mut viewport = doc.inner.get_viewport();
        viewport.window_size = (900, 560);
        doc.inner.set_viewport(viewport);
        doc.inner.add_user_agent_stylesheet(super::STYLE);
        doc.inner.add_user_agent_stylesheet(":root { font-size: 18px; }");
        doc.initial_build();
        doc.inner.resolve(0.0);
        let layout = |selector: &str| {
            let id = doc.inner.query_selector(selector).unwrap().unwrap();
            doc.inner.get_node(id).unwrap().final_layout
        };
        let row = layout(".menu-row");
        let label = layout(".menu-row span");
        let reset = layout(".menu-row button");
        let slider = layout(".slider");
        eprintln!("{key} row={:?} label={:?} reset={:?} slider={:?}", row.size, label.size, reset.size, slider.size);
        assert!(label.size.width > 30.0 && reset.size.width > 30.0);
        assert!(label.location.x + label.size.width <= reset.location.x);
        assert!(reset.location.x + reset.size.width <= row.size.width + 1.0);
        assert!(slider.size.width >= 150.0 && slider.size.height > 0.0);
        assert!(row.location.y + row.size.height <= slider.location.y);
        assert_eq!(doc.inner.query_selector_all(".slider-hit > div").unwrap().len(), slots);
    }
}

#[component]
fn MenuRow(item: MenuItem, open: bool) -> Element {
    let state = use_context::<AppState>();
    match item {
        MenuItem::Separator => rsx! { div { class: "menu-sep" } },
        MenuItem::Action { label, icon, danger, action } => rsx! {
            div {
                class: if danger { "menu-item danger" } else { "menu-item" },
                onclick: move |_| run(state, action.clone()),
                span { "{label}" }
                if let Some(icon) = icon {
                    Svg { icon, size: 16 }
                }
            }
        },
        MenuItem::Check { label, checked, action } => rsx! {
            div { class: "menu-item", onclick: move |_| run(state, action.clone()),
                span { "{label}" }
                div { class: if checked { "menu-check on" } else { "menu-check" },
                    if checked {
                        Svg { icon: Icon::Check, size: 14 }
                    }
                }
            }
        },
        MenuItem::Volume { label, key } => {
            let value = state.settings.read().volumes.get(&key).copied().unwrap_or(1.0);
            let max = sivryn_media::audio::volume_limit(&key);
            let reset_key = key.clone();
            rsx! {
                div { class: "menu-volume",
                    div { class: "menu-row",
                        span { title: "{label}", "{label}" }
                        button {
                            class: "muted small",
                            title: t("call.reset_volume"),
                            onclick: move |_| state.update_settings(|s| s.set_participant_volume(&reset_key, 1.0)),
                            "↺ {(value * 100.0).round()} %"
                        }
                    }
                    Slider {
                        value,
                        min: 0.0,
                        max,
                        steps: (max * 20.0) as u32,
                        onchange: move |v| state.update_settings(|s| s.set_participant_volume(&key, v)),
                    }
                }
            }
        }
        MenuItem::Status { label, status, current } => rsx! {
            div { class: "menu-item", onclick: move |_| run(state, MenuAction::SetStatus(status)),
                span { class: "menu-status",
                    super::widgets::StatusDot { status: Some(status), class: "inline" }
                    "{label}"
                }
                if current {
                    Svg { icon: Icon::Check, size: 14 }
                }
            }
        },
        MenuItem::Submenu { label, icon, .. } => rsx! {
            div { class: if open { "menu-item open" } else { "menu-item" },
                span { "{label}" }
                if let Some(icon) = icon {
                    Svg { icon, size: 16 }
                } else {
                    Svg { icon: Icon::ChevronRight, size: 14 }
                }
            }
        },
        MenuItem::Reactions { channel, message } => rsx! {
            div { class: "menu-reactions",
                for emoji in crate::emoji::QUICK.iter().take(6) {
                    div {
                        key: "{emoji}",
                        class: "menu-reaction emoji",
                        onclick: move |_| run(state, MenuAction::QuickReact(channel, message, emoji.to_string())),
                        "{emoji}"
                    }
                }
            }
        },
    }
}
