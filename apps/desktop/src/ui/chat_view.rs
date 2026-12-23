//! A text channel or DM: header, messages and the message box.

use chrono::{DateTime, Local, TimeZone};
use dioxus_native::prelude::dioxus_core::spawn_forever;
use dioxus_native::prelude::*;
use sivryn_client_core::protocol::model::{ChannelKind, MessageContent, MessageKind};
use sivryn_client_core::protocol::{ChannelId, MessageId, UserId};

use super::icons::{Icon, Svg};
use super::media::{AttachmentView, EmbedView};
use super::widgets::{Avatar, IconButton};
use super::{AppState, Modal, call, emoji_picker, members, menu};
use crate::chat;
use crate::files::{self, PendingFile};
use crate::i18n::t;
use crate::messages::{ChatMessage, fold};
use crate::preview::{self, Segment};

fn matches_filter(content: Option<&MessageContent>, filter_files: bool, needle: &str) -> bool {
    content.is_some_and(|c| {
        (!filter_files || !c.attachments.is_empty())
            && (needle.is_empty()
                || c.body.to_lowercase().contains(needle)
                || c.attachments.iter().any(|a| a.name.to_lowercase().contains(needle)))
    })
}

/// Messages from the same author within this window share one header.
const GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;

/// A channel's messages. `side` is the narrow chat of a voice channel,
/// shown next to the call.
#[component]
pub fn ChatView(channel: ChannelId, #[props(default)] side: bool) -> Element {
    let mut state = use_context::<AppState>();

    // Show the stored history right away, then join the channel's MLS group
    // and fetch anything newer.
    use_effect(use_reactive!(|channel| {
        let Some(s) = state.session.cloned() else { return };
        if state.visible() == Some(channel) {
            state.mark_read(channel);
        }
        if !state.messages.peek().contains_key(&channel) {
            let stored = fold(&chat::history(&s, channel));
            state.messages.write().insert(channel, stored);
        }
        spawn(async move {
            match chat::ensure_group(&s, channel).await {
                Ok(true) => {
                    state.groups_ready.write().insert(channel);
                }
                Ok(false) => return,
                Err(e) => return state.report(Err(e)),
            }
            match chat::catch_up(&s, channel).await {
                Ok(new) => state.on_new_records(&s, channel, new),
                Err(e) => state.report(Err(e)),
            }
        });
    }));

    let Some(info) = state.find_channel(channel) else { return rsx! {} };
    let kind = info.kind;
    let name = state.channel_name(channel);
    let ready = state.groups_ready.read().contains(&channel);
    let (active, hidden) = state
        .call
        .read()
        .as_ref()
        .filter(|c| kind.is_private() && c.channel == channel)
        .map_or((false, false), |c| (true, c.dm_chat_hidden));
    let lobby = !side && state.call.read().is_none();
    let mut members_open = use_signal(|| false);
    let mut files_only = use_signal(|| false);
    let mut searching = use_signal(|| false);
    let mut query = use_signal(String::new);
    let filter_files = lobby && *files_only.read();
    let needle = if lobby && *searching.read() { query.read().trim().to_lowercase() } else { String::new() };
    let filtering = filter_files || !needle.is_empty();
    // A search result is not the reading position in the complete history.
    let scroll_key = format!("{}:{channel}:{filtering}", state.scroll_session.read());
    let show_members = !side
        && !active
        && kind != ChannelKind::Dm
        && if lobby { *members_open.read() } else { state.settings.read().member_list };
    let messages = state.messages.read();
    let list = messages.get(&channel).map(Vec::as_slice).unwrap_or_default();
    // A view of this channel's loaded history only. Never fetch, mark read or alter the underlying records here.
    let filtered = if filtering {
        list.iter()
            .enumerate()
            .filter(|(_, msg)| matches_filter(msg.content.as_ref(), filter_files, &needle))
            .map(|(i, _)| i)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let compact = state.settings.read().appearance.compact;
    let me = state.me();
    let icon = match kind {
        ChannelKind::Dm => Icon::AtSign,
        ChannelKind::Group => Icon::Users,
        ChannelKind::Voice => Icon::Volume,
        ChannelKind::Text => Icon::Hash,
    };
    let dm_partner = (kind == ChannelKind::Dm)
        .then(|| state.dm(channel).and_then(|d| d.members.iter().find(|u| Some(u.id) != me).map(|u| u.id)))
        .flatten();

    rsx! {
        div { class: if side { "chat side" } else if active { "chat night-room" } else { "chat" },
            if side {
                header { class: "topbar",
                    span { class: "topbar-icon", Svg { icon: Icon::Message, size: 18 } }
                    span { class: "topbar-title", "{name}" }
                    span { class: "topbar-spacer" }
                    IconButton { icon: Icon::X, size: 18, title: t("channels.close_chat"), onclick: move |_| state.voice_chat.set(false) }
                }
            } else {
            header { class: "topbar",
                span { class: "topbar-icon", Svg { icon, size: 20 } }
                span {
                    class: "topbar-title",
                    onmousedown: move |e| {
                        if let Some((x, y)) = menu::right_click(&e) {
                            menu::open(state, x, y, menu::channel_items(state, channel));
                        }
                    },
                    "{name}"
                }
                if let Some(partner) = dm_partner {
                    super::widgets::StatusDot { status: state.status_of(partner), class: "inline" }
                }
                span { class: "e2ee-badge", title: t("chat.e2ee_hint"),
                    Svg { icon: Icon::ShieldCheck, size: 14 }
                    {t("chat.e2ee")}
                }
                span { class: "topbar-spacer" }
                if active {
                    super::mixer::RoomTools { private: true }
                    IconButton { icon: Icon::UserPlus, size: 18, title: t("dm.add_people"), onclick: move |_| state.modal.set(Some(Modal::AddToDm(channel))) }
                } else if kind.is_private() {
                    IconButton { icon: Icon::Phone, size: 18, title: t("call.start"), onclick: move |_| call::start(state, channel, false) }
                    IconButton { icon: Icon::Video, size: 18, title: t("call.start_video"), onclick: move |_| call::start(state, channel, true) }
                    IconButton { icon: Icon::UserPlus, size: 18, title: t("dm.add_people"), onclick: move |_| state.modal.set(Some(Modal::AddToDm(channel))) }
                }
                if lobby {
                    button{class:if filter_files{"night-btn selected lobby-files"}else{"night-btn lobby-files"},aria_pressed:"{filter_files}",onclick:move |_|files_only.toggle(),Svg{icon:Icon::Folder,size:16} {t("lobby.files")}}
                    IconButton{icon:if *searching.read(){Icon::X}else{Icon::Search},size:18,title:if *searching.read(){t("common.close")}else{t("lobby.search")},onclick:move |_|{query.set(String::new());searching.toggle();}}
                }
                if !active && kind != ChannelKind::Dm {
                    IconButton {
                        icon: Icon::Users,
                        size: 18,
                        class: if show_members { "members-toggle active" } else { "members-toggle" },
                        title: if show_members { t("members.hide") } else { t("members.show") },
                        onclick: move |_| if lobby {members_open.toggle()}else{state.update_settings(|s| s.member_list = !s.member_list)},
                    }
                }
            }
            }
            if lobby && *searching.read(){
                div{class:"lobby-search", Svg{icon:Icon::Search,size:16}
                    span{class:"lobby-search-label",{t("lobby.search")}} input{autofocus:"true",aria_label:t("lobby.search"),value:"{query}",oninput:move |e|query.set(e.value()),onkeydown:move |e|if e.key()==Key::Escape{e.stop_propagation();query.set(String::new());searching.set(false);}}
                }
            }
            div {class: if active { "chat-flow night-live" } else { "chat-flow" },
            if kind.is_private() {
                call::DmCall { channel }
            }
            // Keep the composer mounted while the side chat is hidden.
            div { class: if hidden { "chat-body night-hidden" } else { "chat-body" },
                div { class: "chat-column",
                    div { class: "messages", "data-stick-bottom": "{scroll_key}",
                        // Pushes a short history to the bottom, next to the message box.
                        div { class: "messages-spacer" }
                        if filtering && filtered.is_empty() {
                            div{class:"lobby-no-results",if filter_files && needle.is_empty() {{t("lobby.empty")}}else{{t("lobby.none")}}}
                        }else if list.is_empty() {
                            ChannelIntro { kind, name: name.clone(), partner: dm_partner }
                        }
                        for (i, msg) in list.iter().enumerate().filter(|(i,_)|!filtering || filtered.binary_search(i).is_ok()) {
                            Fragment { key: "{msg.id}",
                                if filtering || starts_day(list, i) {
                                    div { class: "day-divider",
                                        div { class: "day-line" }
                                        span { "{day_label(msg.created_at)}" }
                                        div { class: "day-line" }
                                    }
                                }
                                MessageView {
                                    channel,
                                    msg: msg.clone(),
                                    reply: reply_preview(state, list, msg),
                                    grouped: !filtering && !compact && continues_group(list, i),
                                    compact,
                                }
                            }
                        }
                    }
                    if ready {
                        ComposerView { channel, name: name.clone(), kind }
                    } else {
                        div { class: "composer-wrap",
                            div { class: "composer waiting",
                                Svg { icon: Icon::Lock, size: 16 }
                                span { {t("chat.waiting_for_key")} }
                            }
                        }
                    }
                }
                if show_members {
                    members::MemberList { channel }
                }
            }
            }
        }
    }
}

#[component]
fn ChannelIntro(kind: ChannelKind, name: String, partner: Option<UserId>) -> Element {
    match kind {
        ChannelKind::Dm => rsx! {
            div { class: "channel-intro",
                Avatar { name: name.clone(), id: partner, size: 72 }
                h2 { "{name}" }
                p { class: "muted", "{t(\"chat.dm_start\")} {name}." }
            }
        },
        ChannelKind::Group => rsx! {
            div { class: "channel-intro",
                div { class: "intro-icon", Svg { icon: Icon::Users, size: 32 } }
                h2 { "{name}" }
                p { class: "muted", {t("chat.group_start")} }
            }
        },
        ChannelKind::Voice => rsx! {
            div { class: "channel-intro",
                div { class: "intro-icon", Svg { icon: Icon::Volume, size: 32 } }
                h2 { "{t(\"chat.welcome\")} {name}" }
                p { class: "muted", {t("chat.voice_chat_hint")} }
            }
        },
        _ => rsx! {
            div { class: "channel-intro",
                div { class: "lobby-mark",
                    svg{width:"92",height:"44",view_box:"0 0 92 44",fill:"none",stroke_width:"3",stroke_linecap:"round",
                        path{d:"M3 5H24L41 22H89",stroke:"#60cbb9"}
                        path{d:"M3 22H41",stroke:"#7db5ff"}
                        path{d:"M3 39H24L41 22",stroke:"#ffc361"}
                        circle{cx:"50",cy:"22",r:"5",fill:"#102347",stroke:"#60cbb9"}
                    }
                    super::icons::Logo{size:44}
                }
                h2 { "{t(\"chat.welcome\")} #{name}" }
                p { class: "muted", {t("lobby.begin")} }
            }
        },
    }
}

/// Author and a short excerpt of the message this one replies to.
fn reply_preview(state: AppState, list: &[ChatMessage], msg: &ChatMessage) -> Option<(Option<UserId>, String)> {
    let target = msg.content.as_ref()?.reply_to?;
    match list.iter().find(|m| m.id == target) {
        Some(m) => Some((Some(m.author), excerpt(state, m))),
        // Older than what is loaded: look in the local store.
        None => {
            let stored = state.session.peek().as_ref().and_then(|s| s.store.record(target).ok().flatten());
            match stored.map(|r| fold(&[r])).and_then(|mut m| m.pop()) {
                Some(m) => Some((Some(m.author), excerpt(state, &m))),
                None => Some((None, t("chat.reply_missing").into())),
            }
        }
    }
}

fn excerpt(state: AppState, m: &ChatMessage) -> String {
    let Some(content) = &m.content else { return t("chat.locked").into() };
    // Excerpts are shown in the open channel.
    let guild = state.channel.peek().and_then(|c| state.guild_of(c));
    let body: String =
        crate::mentions::plain(&content.body, |token| state.mention_label(guild, token)).chars().take(90).collect();
    if !body.trim().is_empty() {
        body.replace('\n', " ")
    } else if let Some(a) = content.attachments.first() {
        a.name.clone()
    } else {
        String::new()
    }
}

#[component]
fn MessageView(
    channel: ChannelId,
    msg: ChatMessage,
    reply: Option<(Option<UserId>, String)>,
    grouped: bool,
    compact: bool,
) -> Element {
    let state = use_context::<AppState>();
    let guild = state.guild_of(channel);
    let author = state.display_name_in(guild, msg.author);
    // In the color of the author's highest colored role.
    let author_style =
        state.role_color(guild, msg.author).map(|c| format!("color: {};", super::roles::hex(c))).unwrap_or_default();
    let time = time_label(msg.created_at);
    let me = state.me();
    let mine = Some(msg.author) == me;
    let editing = state.composer.read().get(&channel).and_then(|c| c.editing) == Some(msg.id);
    let replying = state.composer.read().get(&channel).and_then(|c| c.reply_to) == Some(msg.id);
    let id = msg.id;
    let author_id = msg.author;

    let link = msg.body().and_then(preview::first_link).map(str::to_owned);
    let context = {
        let msg = msg.clone();
        move |e: MouseEvent| {
            if let Some((x, y)) = menu::right_click(&e) {
                e.stop_propagation();
                menu::open(state, x, y, menu::message_items(state, channel, &msg, link.clone()));
            }
        }
    };
    let user_menu = move |e: MouseEvent| {
        if let Some((x, y)) = menu::right_click(&e) {
            e.stop_propagation();
            menu::open(state, x, y, menu::user_items(state, author_id, state.guild_of(channel), None));
        }
    };
    let open_profile = move |_| {
        let mut state = state;
        state.modal.set(Some(Modal::Profile(author_id)));
    };

    let class = match (compact, grouped) {
        (true, _) => "msg compact",
        (false, true) => "msg grouped",
        (false, false) => "msg",
    };
    let highlight = if editing || replying { " highlight" } else { "" };

    let body = rsx! { MessageBody { channel, msg: msg.clone() } };
    let actions = rsx! {
        div { class: "msg-actions",
            div { class: "msg-action", title: t("menu.add_reaction"), onclick: move |_| emoji_picker::open_for_reaction(state, channel, id),
                Svg { icon: Icon::Smile, size: 18 }
            }
            if !mine {
                div { class: "msg-action", title: t("menu.reply"), onclick: move |_| reply_to(state, channel, id),
                    Svg { icon: Icon::Reply, size: 18 }
                }
            }
            if mine && msg.content.is_some() {
                div { class: "msg-action", title: t("menu.edit"), onclick: move |_| start_edit(state, channel, id),
                    Svg { icon: Icon::Pencil, size: 18 }
                }
            }
        }
    };
    let reply_line = reply.map(|(user, text)| {
        let name = user.map(|u| state.display_name_in(guild, u)).unwrap_or_default();
        rsx! {
            div { class: "msg-reply",
                div { class: "reply-spine" }
                Svg { icon: Icon::Reply, size: 13 }
                if !name.is_empty() {
                    span { class: "reply-author", "{name}" }
                }
                span { class: "reply-text", "{text}" }
            }
        }
    });

    if compact {
        return rsx! {
            div { class: "msg-wrap", "data-scroll-anchor": "{id}",
                {reply_line}
                div { class: "{class}{highlight}", onmousedown: context,
                    span { class: "msg-time", "{time}" }
                    span { class: "msg-author", style: "{author_style}", onclick: open_profile, onmousedown: user_menu, "{author}" }
                    div { class: "msg-content", {body} }
                    {actions}
                }
            }
        };
    }
    if grouped && reply_line.is_none() {
        return rsx! {
            div { class: "{class}{highlight}", "data-scroll-anchor": "{id}", onmousedown: context,
                span { class: "msg-gutter", "{time}" }
                div { class: "msg-content", {body} }
                {actions}
            }
        };
    }
    rsx! {
        div { class: "msg{highlight}", "data-scroll-anchor": "{id}", onmousedown: context,
            div { class: "msg-avatar", onclick: open_profile, onmousedown: user_menu,
                Avatar { name: author.clone(), id: Some(msg.author), size: 38 }
            }
            div { class: "msg-content",
                {reply_line}
                div { class: "msg-head",
                    span { class: "msg-author", style: "{author_style}", onclick: open_profile, onmousedown: user_menu, "{author}" }
                    span { class: "msg-time", "{time}" }
                }
                {body}
            }
            {actions}
        }
    }
}

/// Text with clickable links, attachments, previews and reactions.
#[component]
fn MessageBody(channel: ChannelId, msg: ChatMessage) -> Element {
    let state = use_context::<AppState>();
    let Some(content) = msg.content.clone() else {
        return rsx! { div { class: "msg-body locked", {t("chat.locked")} } };
    };
    // A link that is only an image shows just the image.
    let hide_text =
        content.embeds.len() == 1 && content.embeds[0].image_only && content.body.trim() == content.embeds[0].url;
    let jumbo = is_emoji_only(&content.body);
    let me = state.me();

    rsx! {
        if !hide_text && !content.body.is_empty() {
            div { class: if jumbo { "msg-body selectable jumbo" } else { "msg-body selectable" },
                for (i, segment) in preview::segments(&content.body).into_iter().enumerate() {
                    match segment {
                        Segment::Text(text) => rsx! { span { key: "{i}", "{text}" } },
                        Segment::Mention(token) => {
                            let label = state.mention_label(state.guild_of(channel), token);
                            rsx! {
                                span { key: "{i}", class: "link mention", onclick: move |_| open_mention(state, token), "{label}" }
                            }
                        }
                        Segment::Link(url) => {
                            let url = url.to_owned();
                            let open = url.clone();
                            rsx! {
                                span { key: "{i}", class: "link", title: "{url}", onclick: move |_| files::open_link(&open), "{url}" }
                            }
                        }
                    }
                }
                if msg.edited {
                    span { class: "msg-edited", " ({t(\"chat.edited\")})" }
                }
            }
        } else if msg.edited {
            span { class: "msg-edited", "({t(\"chat.edited\")})" }
        }
        if !content.attachments.is_empty() {
            div { class: "attachments",
                for a in content.attachments.iter() {
                    AttachmentView { key: "{a.file_id}", attachment: a.clone() }
                }
            }
        }
        for (i, embed) in content.embeds.iter().enumerate() {
            EmbedView { key: "{i}", embed: embed.clone() }
        }
        if !msg.reactions.is_empty() {
            div { class: "reactions",
                for (emoji, users) in msg.reactions.iter().filter(|(_, u)| !u.is_empty()) {
                    {
                        let mine = me.is_some_and(|me| users.contains(&me));
                        let names: Vec<String> = users.iter().map(|u| state.username(*u)).collect();
                        let emoji = emoji.clone();
                        let e2 = emoji.clone();
                        let id = msg.id;
                        rsx! {
                            div {
                                key: "{emoji}",
                                class: if mine { "reaction mine" } else { "reaction" },
                                title: "{names.join(\", \")}",
                                onclick: move |_| toggle_reaction(state, channel, id, e2.clone()),
                                span { class: "emoji", "{emoji}" }
                                span { class: "reaction-count", "{users.len()}" }
                            }
                        }
                    }
                }
                div {
                    class: "reaction add",
                    title: t("menu.add_reaction"),
                    onclick: move |_| emoji_picker::open_for_reaction(state, channel, msg.id),
                    Svg { icon: Icon::Smile, size: 15 }
                }
            }
        }
    }
}

/// Only emoji (and spaces): shown larger, like elsewhere.
fn is_emoji_only(body: &str) -> bool {
    let trimmed = body.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 24
        && trimmed.chars().all(|c| c.is_whitespace() || (!c.is_ascii() && !c.is_alphanumeric()))
}

fn reply_to(mut state: AppState, channel: ChannelId, message: MessageId) {
    let mut c = state.composer.write();
    let composer = c.entry(channel).or_default();
    composer.editing = None;
    composer.reply_to = Some(message);
}

/// Puts a message into the box for editing.
pub fn start_edit(mut state: AppState, channel: ChannelId, message: MessageId) {
    let body = state
        .messages
        .peek()
        .get(&channel)
        .and_then(|l| l.iter().find(|m| m.id == message))
        .and_then(|m| m.body().map(str::to_owned));
    let Some(body) = body else { return };
    let guild = state.guild_of(channel);
    let (draft, picked) = crate::mentions::decode(&body, |token| state.mention_label(guild, token));
    let mut c = state.composer.write();
    let composer = c.entry(channel).or_default();
    composer.reply_to = None;
    composer.editing = Some(message);
    composer.draft = draft;
    composer.mentions = picked;
}

/// A click on a mention: the person's profile, the text channel, or (after
/// asking) the voice channel.
fn open_mention(mut state: AppState, token: crate::mentions::Token) {
    match token {
        crate::mentions::Token::User(id) => state.modal.set(Some(Modal::Profile(id))),
        crate::mentions::Token::Channel(id) => match state.channel_kind(id) {
            Some(ChannelKind::Voice) => state.modal.set(Some(Modal::JoinVoice(id))),
            Some(_) => state.open_channel(id),
            None => {}
        },
    }
}

/// Adds my reaction, or removes it if I already reacted with this emoji.
pub fn toggle_reaction(state: AppState, channel: ChannelId, message: MessageId, emoji: String) {
    let Some(s) = state.session.cloned() else { return };
    let me = s.user.id;
    let remove = state
        .messages
        .peek()
        .get(&channel)
        .and_then(|l| l.iter().find(|m| m.id == message))
        .is_some_and(|m| m.reactions.iter().any(|(e, users)| *e == emoji && users.contains(&me)));
    spawn_forever(async move {
        match chat::react(&s, channel, message, &emoji, remove).await {
            Ok(record) => state.on_new_records(&s, channel, vec![record]),
            Err(e) => state.report(Err(e)),
        }
    });
}

/// Deletes after the user confirmed.
pub fn delete(mut state: AppState, channel: ChannelId, message: MessageId) {
    let Some(s) = state.session.cloned() else { return };
    state.modal.set(None);
    spawn_forever(async move {
        match chat::delete(&s, channel, message).await {
            Ok(()) => {
                if let Some(list) = state.messages.write().get_mut(&channel) {
                    list.retain(|m| m.id != message);
                }
            }
            Err(e) => state.report(Err(e)),
        }
    });
}

fn add_files(mut state: AppState, channel: ChannelId, files: Vec<PendingFile>) {
    if files.is_empty() {
        return;
    }
    state.composer.write().entry(channel).or_default().files.extend(files);
}

/// Reads files off the UI thread and adds them to the box.
fn add_paths(state: AppState, channel: ChannelId, paths: Vec<std::path::PathBuf>) {
    spawn_forever(async move {
        let read =
            tokio::task::spawn_blocking(move || paths.iter().map(|p| files::prepare_path(p)).collect::<Vec<_>>()).await;
        let Ok(results) = read else { return };
        let mut ok = Vec::new();
        for r in results {
            match r {
                Ok(f) => ok.push(f),
                Err(e) => state.report(Err(e)),
            }
        }
        add_files(state, channel, ok);
    });
}

/// Files dragged onto the window go to the open channel's message box.
pub fn handle_file_drop(mut state: AppState, event: blitz_shell::file_drop::FileDrop) {
    use blitz_shell::file_drop::FileDrop;
    let target = (*state.channel.peek())
        .filter(|c| state.groups_ready.peek().contains(c))
        .filter(|c| state.find_channel(*c).is_some_and(|ch| ch.kind.has_messages()));
    match event {
        FileDrop::Hovered(_) => {
            if target.is_some() && !*state.drag_over.peek() {
                state.drag_over.set(true);
            }
        }
        FileDrop::Cancelled => state.drag_over.set(false),
        FileDrop::Dropped(path) => {
            state.drag_over.set(false);
            match target {
                Some(channel) => add_paths(state, channel, vec![path]),
                None => state.toast(t("chat.drop_nowhere"), false),
            }
        }
    }
}

fn pick_files(state: AppState, channel: ChannelId) {
    spawn_forever(async move {
        let Some(handles) = rfd::AsyncFileDialog::new().set_title(t("chat.attach")).pick_files().await else { return };
        let paths = handles.iter().map(|h| h.path().to_path_buf()).collect();
        add_paths(state, channel, paths);
    });
}

fn begin_send(c: &mut super::Composer, online: bool) -> bool {
    if c.sending || c.pasting || !online {
        return false;
    }
    c.sending = true;
    if c.editing.is_none() && !c.files.is_empty() {
        c.upload = Some(super::Upload::new());
        c.upload_position = (1, c.files.len());
    }
    true
}

fn cancel_upload(c: &mut super::Composer, ticket: &super::Upload) -> bool {
    if c.upload.as_ref() != Some(ticket) {
        return false;
    }
    ticket.cancel();
    c.upload = None;
    c.upload_position = (0, 0);
    c.sending = false;
    true
}

fn commit_upload(c: &mut super::Composer, ticket: &super::Upload) -> bool {
    if c.upload.as_ref() != Some(ticket) {
        return false;
    }
    c.upload = None;
    c.upload_position = (0, 0);
    true
}

async fn prepare_attachments(
    s: &crate::session::Session,
    channel: ChannelId,
    files: &[PendingFile],
    mut progress: impl FnMut(usize),
) -> Result<Vec<sivryn_client_core::protocol::model::Attachment>, String> {
    let mut attachments = Vec::with_capacity(files.len());
    for (i, file) in files.iter().enumerate() {
        progress(i + 1);
        attachments.push(files::upload(s, channel, file).await.map_err(|e| format!("{}: {e}", file.name))?);
    }
    Ok(attachments)
}

fn finish_send(c: &mut super::Composer, sent: &super::Composer, ok: bool) {
    c.sending = false;
    c.upload = None;
    c.upload_position = (0, 0);
    if ok {
        confirm_delivery(c, sent, true);
    }
}

fn confirm_delivery(c: &mut super::Composer, sent: &super::Composer, same: bool) {
    if same
        && c.draft == sent.draft
        && c.reply_to == sent.reply_to
        && c.editing == sent.editing
        && c.mentions == sent.mentions
    {
        c.draft.clear();
        c.mentions.clear();
        c.reply_to = None;
        c.editing = None;
    }
    if !same || sent.editing.is_none() {
        c.files.retain(|f| !sent.files.iter().any(|g| std::sync::Arc::ptr_eq(&f.bytes, &g.bytes)));
    }
}

fn same_session(state: AppState, s: &crate::session::Session) -> bool {
    state.session.peek().as_ref().is_some_and(|active| std::rc::Rc::ptr_eq(&active.store, &s.store))
}

// A lost HTTP response is not evidence that the server rejected the message.
// A check never performs a POST, even if the previous envelope is missing.
pub(super) fn check_pending(mut state: AppState, channel: ChannelId, manual: bool) -> bool {
    let Some(s) = state.session.cloned() else {
        return false;
    };
    if state.composer.peek().get(&channel).is_some_and(|c| c.sending) {
        return true;
    }
    let pending = match s.store.pending_send(channel) {
        Ok(None) => return false,
        Ok(Some(p)) => p,
        Err(_) => {
            state.toast(t("chat.draft_error"), true);
            return true;
        }
    };
    let mut submitted = state.composer.peek().get(&channel).cloned().unwrap_or_default();
    submitted.files = std::mem::take(&mut submitted.awaiting_files);
    {
        let mut map = state.composer.write();
        let current = map.entry(channel).or_default();
        current.sending = true;
        current.checking_delivery = true;
    }
    spawn_forever(async move {
        let result = pending.lookup(&s, channel).await;
        if !same_session(state, &s) {
            return;
        }
        let mut map = state.composer.write();
        let c = map.entry(channel).or_default();
        c.sending = false;
        let mut confirmed = None;
        let notice = match result {
            Ok(Some(record)) => {
                let content = record.content.as_ref().unwrap();
                // The user may already be composing a different message.
                let same = crate::mentions::encode(submitted.draft.trim(), &submitted.mentions) == content.body
                    && submitted.reply_to == content.reply_to
                    && submitted.editing == record.target;
                confirm_delivery(c, &submitted, same);
                confirmed = Some(record);
                "chat.confirmed"
            }
            Ok(None) if manual => "chat.not_found",
            Ok(None) | Err(_) => {
                drop(map);
                state.toast(t("chat.check_again"), true);
                return;
            }
        };
        c.awaiting_files.clear();
        c.checking_delivery = false;
        let saved = s.store.complete_send(channel, c);
        drop(map);
        if let Some(record) = confirmed {
            state.on_new_records(&s, channel, vec![record]);
        }
        if saved.is_err() {
            state.toast(t("chat.draft_error"), true);
        } else {
            state.toast(t(notice), false);
        }
    });
    true
}

fn send(mut state: AppState, channel: ChannelId) {
    if state.composer.peek().get(&channel).is_some_and(|c| c.pasting) {
        return;
    }
    let Some(s) = state.session.cloned() else { return };
    let online = *state.connection.peek() == super::Connection::Online;
    if !online {
        state.toast(t("chat.offline_draft"), true);
        return;
    }
    if check_pending(state, channel, true) {
        return;
    }
    let c = state.composer.peek().get(&channel).cloned().unwrap_or_default();
    let body = crate::mentions::encode(c.draft.trim(), &c.mentions);
    let previews = state.settings.peek().link_previews;
    let mut embeds = Vec::new();
    if let Some(target) = c.editing {
        let Some(original) = state
            .messages
            .peek()
            .get(&channel)
            .and_then(|l| l.iter().find(|m| m.id == target))
            .and_then(|m| m.content.clone())
        else {
            return;
        };
        let delete = body.is_empty() && original.attachments.is_empty();
        if delete || body == original.body {
            finish_send(state.composer.write().entry(channel).or_default(), &c, true);
            if delete {
                state.modal.set(Some(Modal::ConfirmDelete(channel, target)));
            }
            return;
        }
        if previews && let Some(url) = preview::first_link(&body) {
            embeds = original.embeds.into_iter().filter(|e| e.url == url).collect();
        }
    } else if body.is_empty() && c.files.is_empty() {
        return;
    }
    if s.store.save_draft(channel, &c).is_err() {
        state.toast(t("chat.draft_error"), true);
        return;
    }
    let ticket = {
        let mut map = state.composer.write();
        let current = map.entry(channel).or_default();
        if !begin_send(current, online) {
            return;
        }
        current.upload.clone()
    };
    spawn_forever(async move {
        let mut content = MessageContent { body, reply_to: c.reply_to, embeds, ..Default::default() };
        if let Some(ticket) = &ticket {
            let job = prepare_attachments(&s, channel, &c.files, |n| {
                if same_session(state, &s) {
                    if let Some(current) = state.composer.write().get_mut(&channel)
                        && current.upload.as_ref() == Some(ticket)
                    {
                        current.upload_position.0 = n;
                    }
                }
            });
            let Some(result) = ticket.run(job).await else {
                return;
            };
            if !same_session(state, &s) {
                return;
            }
            match result {
                Ok(files) => content.attachments = files,
                Err(e) => {
                    finish_send(state.composer.write().entry(channel).or_default(), &c, false);
                    state.report(Err(e));
                    return;
                }
            }
        }
        if previews
            && content.embeds.is_empty()
            && let Some(url) = preview::first_link(&content.body)
        {
            let build = preview::build(&s, channel, url);
            let preview = if let Some(token) = &ticket {
                let Some(preview) = token.run(build).await else {
                    return;
                };
                preview
            } else {
                build.await
            };
            content.embeds.extend(preview);
        }
        if !same_session(state, &s) {
            return;
        }
        // No cancellation beyond this point: delivery can be ambiguous once POST starts.
        if let Some(token) = &ticket
            && !commit_upload(state.composer.write().entry(channel).or_default(), token)
        {
            return;
        }

        let kind = if c.editing.is_some() { MessageKind::Edit } else { MessageKind::Message };
        let result = chat::send_inner(&s, channel, content, kind, c.editing, true).await;
        if !same_session(state, &s) {
            return;
        }
        let mut map = state.composer.write();
        let current = map.entry(channel).or_default();
        finish_send(current, &c, result.is_ok());
        if c.editing.is_none() && result.is_err() && s.store.pending_send(channel).ok().flatten().is_some() {
            current.awaiting_files = c.files.clone();
        }
        let saved =
            if result.is_ok() { s.store.complete_send(channel, current) } else { s.store.save_draft(channel, current) };
        drop(map);
        if saved.is_err() {
            state.toast(t("chat.draft_error"), true);
        }
        match result {
            Ok(record) => state.on_new_records(&s, channel, vec![record]),
            Err(e) => {
                if !check_pending(state, channel, false) {
                    state.report(Err(e));
                }
            }
        }
    });
}

/// The last message I can edit, for the Up key.
fn last_own_message(state: AppState, channel: ChannelId) -> Option<MessageId> {
    let me = state.me()?;
    state.messages.peek().get(&channel)?.iter().rev().find(|m| m.author == me && m.content.is_some()).map(|m| m.id)
}

/// The `id` of a channel's message box.
pub fn composer_id(channel: ChannelId) -> String {
    format!("composer-{channel}")
}

/// Puts the cursor back into a channel's message box (at the end).
pub fn focus_composer(channel: ChannelId) {
    blitz_dom::input_editing::request_focus(&composer_id(channel));
    blitz_shell::canvas_frames::request_frame();
}

/// A suggestion while typing `@` or `#`.
#[derive(Clone, PartialEq)]
struct Suggestion {
    /// What goes into the message box, e.g. `@Ann` or `#general`.
    label: String,
    token: crate::mentions::Token,
    /// Account name (people) or nothing.
    detail: String,
    user: Option<UserId>,
    voice: bool,
}

/// People (for `@`) or channels (for `#`) matching what was typed.
fn suggestions(state: AppState, channel: ChannelId, trigger: char, typed: &str) -> Vec<Suggestion> {
    use crate::mentions::Token;
    let typed = typed.to_lowercase();
    let guild = state.guild_of(channel);
    let matches = |name: &str, extra: &str| {
        typed.is_empty() || name.to_lowercase().contains(&typed) || extra.to_lowercase().contains(&typed)
    };
    let mut out: Vec<Suggestion> = Vec::new();
    if trigger == '@' {
        let people: Vec<(UserId, String)> = match guild {
            Some(g) => state
                .members
                .read()
                .get(&g)
                .map(|l| l.iter().map(|m| (m.user.id, m.user.username.clone())).collect())
                .unwrap_or_default(),
            None => state
                .dm(channel)
                .map(|d| d.members.iter().map(|u| (u.id, u.username.clone())).collect())
                .unwrap_or_default(),
        };
        for (id, username) in people {
            let name = state.display_name_in(guild, id);
            if matches(&name, &username) {
                out.push(Suggestion {
                    label: format!("@{name}"),
                    token: Token::User(id),
                    detail: format!("@{username}"),
                    user: Some(id),
                    voice: false,
                });
            }
        }
        // Names that start with what was typed first, then alphabetical.
        out.sort_by_key(|s| (!s.label[1..].to_lowercase().starts_with(&typed), s.label.to_lowercase()));
    } else if let Some(g) = guild {
        let channels: Vec<sivryn_client_core::protocol::model::Channel> =
            state.guilds.read().iter().find(|x| x.guild.id == g).map(|x| x.channels.clone()).unwrap_or_default();
        for c in channels.into_iter().filter(|c| matches!(c.kind, ChannelKind::Text | ChannelKind::Voice)) {
            if matches(&c.name, "") {
                out.push(Suggestion {
                    label: format!("#{}", c.name),
                    token: Token::Channel(c.id),
                    detail: String::new(),
                    user: None,
                    voice: c.kind == ChannelKind::Voice,
                });
            }
        }
    }
    out.truncate(8);
    out
}

/// Puts a suggestion in place of what is being typed.
fn pick_suggestion(mut state: AppState, channel: ChannelId, suggestion: &Suggestion) {
    let mut all = state.composer.write();
    let c = all.entry(channel).or_default();
    let Some((_, _, start)) = crate::mentions::query(&c.draft) else { return };
    c.draft.truncate(start);
    c.draft.push_str(&suggestion.label);
    c.draft.push(' ');
    if !c.mentions.iter().any(|m| m.label == suggestion.label) {
        c.mentions.push(crate::mentions::Picked { label: suggestion.label.clone(), token: suggestion.token });
    }
}

/// Reuse the local 48px thumbnail; no full-image decode or network on render.
#[component]
fn DraftThumbnail(encoded: String) -> Element {
    use super::media::{FrameCanvas, Frames};
    let frames =
        use_hook(move || files::decode_thumbnail(&encoded).map(|f| Frames(tokio::sync::watch::channel(Some(f)).1)));
    rsx! {div { class:"pending-thumbnail",
        if let Some(frames)=frames && try_consume_context::<dioxus_native::DioxusNativeWindowRenderer>().is_some() {
            FrameCanvas {frames}
        }else{
            Svg {icon:Icon::Image,size:26}
        }
    }}
}

#[component]
fn ComposerView(channel: ChannelId, name: String, kind: ChannelKind) -> Element {
    let mut state = use_context::<AppState>();
    let composer = state.composer.read().get(&channel).cloned().unwrap_or_default();
    // Suggestions while typing `@` or `#` (Escape hides them for this text).
    let mut selected = use_signal(|| 0usize);
    let mut dismissed = use_signal(|| None::<String>);
    let found = match crate::mentions::query(&composer.draft) {
        Some((trigger, typed, _)) if dismissed.read().as_deref() != Some(composer.draft.as_str()) => {
            suggestions(state, channel, trigger, typed)
        }
        _ => Vec::new(),
    };
    let popup = !found.is_empty();
    let current = (*selected.read()).min(found.len().saturating_sub(1));
    let found_for_keys = found.clone();
    let placeholder = match kind {
        ChannelKind::Dm | ChannelKind::Group => format!("{} {name}", t("chat.message_to")),
        _ => format!("{} #{name}", t("chat.message_to")),
    };
    let reply_name = composer.reply_to.and_then(|id| {
        state
            .messages
            .read()
            .get(&channel)
            .and_then(|l| l.iter().find(|m| m.id == id))
            .map(|m| state.display_name_in(state.guild_of(channel), m.author))
    });
    let drag = *state.drag_over.read();
    let mut cancel = move || {
        let mut all = state.composer.write();
        let c = all.entry(channel).or_default();
        if c.editing.take().is_some() {
            c.draft.clear();
        }
        c.reply_to = None;
    };

    rsx! {
        div { class: "composer-wrap",
            if composer.pasting {
                div { class: "composer-bar paste-progress", {t("chat.paste_busy")} }
            } else if let Some(ticket)=composer.upload.clone() {
                div {class:"composer-bar upload-strip",title:t("chat.uploading"),
                    span {style:"min-width:0;overflow-wrap:anywhere;",{t("chat.file_progress")} " {composer.upload_position.0}/{composer.upload_position.1}"}
                    button {class:"button small cancel-upload",style:"flex-shrink:0;",onclick:move |_|{
                        let stopped=state.composer.write().get_mut(&channel).is_some_and(|c|cancel_upload(c,&ticket));
                        if stopped{state.toast(t("chat.cancelled"),false);}
                    },{t("common.cancel")}}
                }
            } else if *state.connection.read()!=super::Connection::Online {
                div { class:"composer-bar", {t("chat.offline_draft")} }
            } else if composer.checking_delivery && !composer.sending {
                div { class:"composer-bar", {t("chat.check_again")}
                    button {class:"button small",onclick:move |_|send(state,channel),{t("chat.check_action")}}
                }
            } else if composer.sending {
                div { class:"composer-bar", {t("common.wait")} }
            }
            if let Some(name) = reply_name {
                div { class: "composer-bar",
                    span { "{t(\"chat.replying_to\")} " strong { "{name}" } }
                    div { class: "bar-close", onclick: move |_| cancel(), Svg { icon: Icon::X, size: 14 } }
                }
            }
            if composer.editing.is_some() {
                div { class: "composer-bar",
                    span { {t("chat.editing")} }
                    span { class: "muted small", {t("chat.editing_hint")} }
                    div { class: "bar-close", onclick: move |_| cancel(), Svg { icon: Icon::X, size: 14 } }
                }
            }
            if !composer.files.is_empty() {
                div { class: if composer.sending { "pending-files sending" } else { "pending-files" },
                    for (i, f) in composer.files.iter().enumerate() {
                        div { key: "{i}", class: "pending-file",
                            div { class: "pending-icon",
                                if f.is_image() && f.thumbnail.is_some() {
                                    // Key the canvas by the tiny preview, not the attachment's list index.
                                    for thumb in f.thumbnail.iter() {
                                        DraftThumbnail {key:"{thumb}",encoded:thumb.clone()}
                                    }
                                } else if f.is_image() { Svg { icon: Icon::Image, size: 26 } } else { Svg { icon: Icon::File, size: 26 } }
                            }
                            div { class: "pending-name", "{f.name}" }
                            div { class: "muted small", "{files::human_size(f.bytes.len() as u64)}" }
                            if !composer.sending {
                                div {
                                    class: "pending-remove",
                                    title: t("common.remove"),
                                    onclick: move |_| {
                                        if let Some(c) = state.composer.write().get_mut(&channel)
                                            && i < c.files.len()
                                        {
                                            c.files.remove(i);
                                        }
                                    },
                                    Svg { icon: Icon::Trash, size: 15 }
                                }
                            }
                        }
                    }

                }
            }
            if popup {
                div { class: "mention-popup",
                    for (i, sug) in found.iter().cloned().enumerate() {
                        div {
                            key: "{i}",
                            class: if i == current { "mention-option active" } else { "mention-option" },
                            onmousemove: move |_| {
                                if *selected.peek() != i {
                                    selected.set(i);
                                }
                            },
                            onclick: {
                                let sug = sug.clone();
                                move |_| {
                                    pick_suggestion(state, channel, &sug);
                                    selected.set(0);
                                }
                            },
                            match sug.user {
                                Some(id) => rsx! { Avatar { name: sug.label[1..].to_string(), id: Some(id), size: 24 } },
                                None => rsx! {
                                    span { class: "mention-icon",
                                        if sug.voice { Svg { icon: Icon::Volume, size: 16 } } else { Svg { icon: Icon::Hash, size: 16 } }
                                    }
                                },
                            }
                            span { class: "mention-label", "{sug.label}" }
                            span { class: "muted small", "{sug.detail}" }
                        }
                    }
                }
            }
            div { class: if drag { "composer drop" } else { "composer" },
                div { class: "composer-button", title: t("chat.attach"), onclick: move |_| pick_files(state, channel),
                    Svg { icon: Icon::CirclePlus, size: 20 }
                }
                if drag {
                    span { class: "drop-hint", Svg { icon: Icon::Upload, size: 16 } {t("chat.drop_here")} }
                } else {
                    // Grows with its text; Enter sends, Shift+Enter starts a new line.
                    textarea {
                        "data-autogrow": "true",
                        rows: "1",
                        // Opening a chat puts the cursor here (the view is
                        // rebuilt per channel, so this applies to each one).
                        autofocus: "true",
                        id: "{composer_id(channel)}",
                        onmousedown: move |e| {
                            if let Some((x, y)) = super::menu::right_click(&e) {
                                e.stop_propagation();
                                super::menu::open(state, x, y, super::menu::text_input_items());
                            }
                        },
                        value: "{composer.draft}",
                        placeholder: "{placeholder}",
                        oninput: move |e| {
                            state.composer.write().entry(channel).or_default().draft = e.value();
                            selected.set(0);
                        },
                        onkeydown: move |e| match e.key() {
                            _ if super::paste::on_key(state,channel,&e) => {},
                            // With suggestions open, the keys move through and pick them.
                            Key::ArrowDown if !found_for_keys.is_empty() => {
                                selected.set((current + 1) % found_for_keys.len());
                            }
                            Key::ArrowUp if !found_for_keys.is_empty() => {
                                selected.set((current + found_for_keys.len() - 1) % found_for_keys.len());
                            }
                            Key::Enter | Key::Tab if !found_for_keys.is_empty() => {
                                e.prevent_default();
                                if let Some(sug) = found_for_keys.get(current) {
                                    pick_suggestion(state, channel, sug);
                                }
                                selected.set(0);
                            }
                            Key::Escape if !found_for_keys.is_empty() => {
                                let draft = state.composer.peek().get(&channel).map(|c| c.draft.clone());
                                dismissed.set(draft);
                            }
                            Key::Enter if !e.modifiers().shift() => {
                                // Sent, not a new line in the box.
                                e.prevent_default();
                                send(state, channel);
                            }
                            Key::Escape => cancel(),
                            Key::ArrowUp => {
                                let empty = state.composer.peek().get(&channel).is_none_or(|c| c.draft.is_empty());
                                if empty && let Some(id) = last_own_message(state, channel) {
                                    start_edit(state, channel, id);
                                }
                            }
                            _ => {}
                        },
                    }
                }
                div { class: "composer-button", title: t("emoji.title"), onclick: move |_| emoji_picker::open_for_composer(state, channel),
                    Svg { icon: Icon::Smile, size: 20 }
                }
                div { class: "send-button", onclick: move |_| send(state, channel), Svg { icon: Icon::Send, size: 18 } }
            }
        }
    }
}

/// "Delete message?" dialog.
#[component]
pub fn ConfirmDelete(channel: ChannelId, message: MessageId) -> Element {
    let mut state = use_context::<AppState>();
    let preview = state
        .messages
        .read()
        .get(&channel)
        .and_then(|l| l.iter().find(|m| m.id == message).map(|m| excerpt(state, m)))
        .unwrap_or_default();
    rsx! {
        div { class: "overlay", onclick: move |_| state.modal.set(None),
            div { class: "dialog", onclick: move |e| e.stop_propagation(),
                div { class: "dialog-header",
                    h2 { {t("chat.delete_title")} }
                    IconButton { icon: Icon::X, size: 18, onclick: move |_| state.modal.set(None) }
                }
                p { class: "muted", {t("chat.delete_hint")} }
                if !preview.is_empty() {
                    div { class: "delete-preview", "{preview}" }
                }
                div { class: "dialog-actions",
                    button { class: "button ghost", onclick: move |_| state.modal.set(None), {t("common.cancel")} }
                    button { class: "button danger", onclick: move |_| delete(state, channel, message), {t("menu.delete")} }
                }
            }
        }
    }
}

fn local(ms: i64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

fn starts_day(list: &[ChatMessage], i: usize) -> bool {
    let day = |m: &ChatMessage| local(m.created_at).map(|d| d.date_naive());
    i == 0 || day(&list[i]) != day(&list[i - 1])
}

fn continues_group(list: &[ChatMessage], i: usize) -> bool {
    i > 0
        && !starts_day(list, i)
        && list[i].author == list[i - 1].author
        && list[i].created_at - list[i - 1].created_at < GROUP_WINDOW_MS
}

fn time_label(ms: i64) -> String {
    local(ms).map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

fn day_label(ms: i64) -> String {
    let Some(d) = local(ms) else { return String::new() };
    let today = Local::now().date_naive();
    match (today - d.date_naive()).num_days() {
        0 => t("chat.today").into(),
        1 => t("chat.yesterday").into(),
        _ => d.format("%d.%m.%Y").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::is_emoji_only;

    #[test]
    fn uploads14_cancel_visible_in_narrow_chat() {
        use super::super::{Connection, STYLE, register_fonts, use_initial_state};
        use super::{ChannelId, ChannelKind, ComposerView};
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        use dioxus_native::prelude::*;
        fn panel(online: bool) -> Element {
            let mut state = use_initial_state(crate::settings::Settings::default);
            use_context_provider(|| state);
            let channel = use_hook(move || {
                let ch = ChannelId::new();
                state.connection.set(if online { Connection::Online } else { Connection::Offline });
                let mut map = state.composer.write();
                let c = map.entry(ch).or_default();
                c.draft = "текст".into();
                c.files.push(crate::files::prepare("отчёт.txt".into(), vec![1]));
                c.files.push(crate::files::prepare("следующий.txt".into(), vec![2]));
                super::begin_send(c, true);
                ch
            });
            rsx! {div {class:"root theme-dark",div{class:"chat",style:"width:280px;max-width:280px;", ComposerView{channel,name:"general".to_string(),kind:ChannelKind::Text}}}}
        }
        register_fonts();
        for online in [false, true] {
            let mut doc =
                dioxus_native::DioxusDocument::new(VirtualDom::new_with_props(panel, online), Default::default());
            let mut vp = doc.inner.get_viewport();
            vp.window_size = (900, 560);
            doc.inner.set_viewport(vp);
            doc.inner.add_user_agent_stylesheet(STYLE);
            doc.inner.add_user_agent_stylesheet(":root { font-size: 18px; }");
            doc.initial_build();
            doc.inner.resolve(0.0);
            let rect = |s: &str| {
                doc.inner
                    .get_node(doc.inner.query_selector(s).unwrap().unwrap_or_else(|| panic!("missing {s}")))
                    .unwrap()
                    .final_layout
            };
            let b = rect(".cancel-upload");
            let bar = rect(".upload-strip");
            assert!(
                bar.size.width <= 280.
                    && b.size.width >= 60.
                    && b.size.height >= 24.
                    && b.location.x + b.size.width <= bar.size.width + 1.
            );
            assert!(rect("textarea").size.width > 60.);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn uploads14_cancel_guards_retry_and_post() {
        use super::{begin_send, cancel_upload, commit_upload};
        let mut c = crate::ui::Composer {
            draft: "Текст".into(),
            reply_to: Some(super::MessageId::new()),
            files: vec![crate::files::prepare("A.txt".into(), vec![1])],
            ..Default::default()
        };
        let before = c.clone();
        assert!(begin_send(&mut c, true));
        let first = c.upload.clone().unwrap();
        assert!(!begin_send(&mut c, true));
        c.draft.push('!');
        c.files.push(crate::files::prepare("B.txt".into(), vec![2]));
        assert!(cancel_upload(&mut c, &first));
        assert!(!c.sending && c.draft == "Текст!" && c.reply_to == before.reply_to && c.files.len() == 2);
        assert!(first.run(async { panic!("canceled work started") }).await.is_none());
        assert!(begin_send(&mut c, true));
        let second = c.upload.clone().unwrap();
        assert!(!cancel_upload(&mut c, &first) && !commit_upload(&mut c, &first));
        assert!(second.run(async { true }).await.unwrap());
        assert!(commit_upload(&mut c, &second));
        assert!(!cancel_upload(&mut c, &second) && c.sending && c.upload.is_none());
        assert!(!begin_send(&mut c, true));
        super::finish_send(&mut c, &before, false);
        assert!(!c.sending && c.files.len() == 2 && c.draft == "Текст!");
    }

    #[test]
    fn chat_status_keeps_box_available_in_narrow_panel() {
        use super::super::{Connection, STYLE, register_fonts, use_initial_state};
        use super::{ChannelId, ChannelKind, ComposerView};
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        use dioxus_native::prelude::*;
        fn panel(online: bool) -> Element {
            let mut state = use_initial_state(crate::settings::Settings::default);
            use_context_provider(|| state);
            let channel = use_hook(move || {
                let ch = ChannelId::new();
                state.connection.set(if online { Connection::Online } else { Connection::Offline });
                let mut map = state.composer.write();
                let c = map.entry(ch).or_default();
                c.draft = "текст после разрыва".into();
                c.checking_delivery = true;
                ch
            });
            rsx! {div { class:"root theme-dark",div{class:"chat",style:"width:280px;max-width:280px;", ComposerView{channel,name:"general".to_string(),kind:ChannelKind::Text}}}}
        }
        register_fonts();
        for online in [false, true] {
            let mut doc =
                dioxus_native::DioxusDocument::new(VirtualDom::new_with_props(panel, online), Default::default());
            let mut vp = doc.inner.get_viewport();
            vp.window_size = (900, 560);
            doc.inner.set_viewport(vp);
            doc.inner.add_user_agent_stylesheet(STYLE);
            doc.inner.add_user_agent_stylesheet(":root { font-size: 18px; }");
            doc.initial_build();
            doc.inner.resolve(0.0);
            let size = |selector: &str| {
                doc.inner.get_node(doc.inner.query_selector(selector).unwrap().unwrap()).unwrap().final_layout.size
            };
            assert!(size(".composer-bar").width <= 280. && size(".composer-bar").height >= 20.);
            assert!(size("textarea").width > 60.);
            assert_eq!(doc.inner.query_selector(".composer-bar button").unwrap().is_some(), online);
            if online {
                assert!(size(".composer-bar button").width >= 70.);
            }
        }
    }

    #[test]
    fn chat_attachment_receipt_keeps_new_files_only() {
        let file = crate::files::prepare("same.txt".into(), b"one".to_vec());
        let fresh = crate::files::prepare("same.txt".into(), b"two".to_vec());
        let submitted =
            crate::ui::Composer { draft: "Следующий".into(), files: vec![file.clone()], ..Default::default() };
        let mut current = submitted.clone();
        current.files.push(fresh.clone());
        super::confirm_delivery(&mut current, &submitted, false);
        assert_eq!(current.draft, "Следующий");
        assert!(current.files == vec![fresh]);
    }

    #[test]
    fn paste16_no_partial_send_while_encoding() {
        let mut c = crate::ui::Composer { draft: "Текст".into(), pasting: true, ..Default::default() };
        assert!(!super::begin_send(&mut c, true));
        assert!(!c.sending);
        c.pasting = false;
        assert!(super::begin_send(&mut c, true));
    }

    #[test]
    fn chat_send_guard_preserves_new_input() {
        let mut c = crate::ui::Composer {
            draft: "Привет".into(),
            reply_to: Some(super::MessageId::new()),
            ..Default::default()
        };
        let original = c.clone();
        assert!(super::begin_send(&mut c, true));
        assert!(!super::begin_send(&mut c, true));
        super::finish_send(&mut c, &original, false);
        assert!(c == original);
        assert!(!super::begin_send(&mut c, false));
        assert!(c == original);
        assert!(super::begin_send(&mut c, true));
        c.draft = "Следующее".into();
        super::finish_send(&mut c, &original, true);
        assert_eq!(c.draft, "Следующее");
        assert!(!c.sending);
        let next = c.clone();
        assert!(super::begin_send(&mut c, true));
        super::finish_send(&mut c, &next, true);
        assert!(c.draft.is_empty() && c.reply_to.is_none());
    }

    #[test]
    fn lobby_filter_matches_local_text_and_filenames() {
        let mut content =
            super::MessageContent { body: "Собираемся у моста".into(), ..Default::default() };
        assert!(super::matches_filter(Some(&content), false, "моста"));
        assert!(!super::matches_filter(Some(&content), true, "моста"));
        assert!(!super::matches_filter(None, false, "моста"));
        content.attachments.push(serde_json::from_value(serde_json::json!({"file_id":sivryn_client_core::protocol::FileId::new(),"name":"Маяк.png","mime":"image/png","size":17,"key":""})).unwrap());
        assert!(super::matches_filter(Some(&content), true, "маяк"));
        assert!(super::matches_filter(Some(&content), true, ""));
        assert!(!super::matches_filter(Some(&content), true, "река"));
    }

    #[test]
    fn emoji_only_messages() {
        assert!(is_emoji_only("👍"));
        assert!(is_emoji_only(" 🎉 🔥 "));
        assert!(!is_emoji_only("ok 👍"));
        assert!(!is_emoji_only("äöü"));
        assert!(!is_emoji_only(""));
    }
}
