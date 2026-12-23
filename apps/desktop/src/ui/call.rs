//! Calls: voice channels and DM calls, the participant grid, controls,
//! incoming calls, the AFK move and the screen picker.

use std::cell::RefCell;
use std::rc::Rc;

use dioxus_native::prelude::dioxus_core::spawn_forever;
use dioxus_native::prelude::*;
use dioxus_native::use_wgpu;
use sivryn_client_core::protocol::ChannelId;
use sivryn_client_core::protocol::media::ContentHint;
use sivryn_media::{
    CallEvent, CameraShare, LoopbackTarget, ScreenAudio, ScreenShare, ScreenSource, Sound, SourceKind, SourcePreviews,
    TrackSource, VideoFeed, VoiceCall, list_sources, screen_volume_key, window_process,
};

use super::icons::{Icon, Svg};
use super::media::{FrameCanvas, Frames};
use super::widgets::{Avatar, IconButton, Toggle};
use super::{AppState, CallState, Focus, Modal, Participant, Services};
use crate::chat;
use crate::i18n::t;
use crate::settings::{SCREEN_FPS, ScreenResolution};
use crate::video_surface::{SharedView, VideoSurface, View};

/// Joins a voice channel and shows it, after asking when that means leaving
/// another one (unless the user turned the question off).
pub fn join_channel(mut state: AppState, channel: ChannelId) {
    let elsewhere = state.call.peek().as_ref().is_some_and(|c| c.channel != channel);
    if elsewhere && state.settings.peek().confirm_voice_switch {
        state.modal.set(Some(Modal::SwitchVoice(channel)));
        return;
    }
    show_and_join(state, channel);
}

fn show_and_join(mut state: AppState, channel: ChannelId) {
    state.home.set(false);
    if let Some(g) = state.guild_of(channel) {
        state.guild.set(Some(g));
    }
    state.channel.set(Some(channel));
    if !state.call.peek().as_ref().is_some_and(|c| c.channel == channel) {
        start(state, channel, false);
    }
}

/// "Join this voice channel?", for a channel mentioned in the chat.
#[component]
pub fn JoinVoiceDialog(channel: ChannelId) -> Element {
    let mut state = use_context::<AppState>();
    let name = state.channel_name(channel);
    let join = move |_| {
        state.modal.set(None);
        show_and_join(state, channel);
    };
    rsx! {
        div { class: "overlay", onclick: move |_| state.modal.set(None),
            div { class: "dialog", onclick: move |e| e.stop_propagation(),
                div { class: "dialog-header",
                    h2 { {t("call.join_title")} }
                    IconButton { icon: Icon::X, size: 18, onclick: move |_| state.modal.set(None) }
                }
                p { class: "muted", "„{name}“ {t(\"call.join_text\")}" }
                div { class: "dialog-actions",
                    button { class: "button ghost", onclick: move |_| state.modal.set(None), {t("common.cancel")} }
                    button { class: "button primary", autofocus: "true", onclick: join, {t("call.join")} }
                }
            }
        }
    }
}

/// "You're in another voice channel. Switch?"
#[component]
pub fn SwitchVoiceDialog(channel: ChannelId) -> Element {
    let mut state = use_context::<AppState>();
    let mut dont_ask = use_signal(|| false);
    let name = state.channel_name(channel);
    let current = state.call.read().as_ref().map(|c| state.channel_name(c.channel)).unwrap_or_default();
    let switch = move |_| {
        if *dont_ask.peek() {
            state.update_settings(|s| s.confirm_voice_switch = false);
        }
        state.modal.set(None);
        show_and_join(state, channel);
    };
    rsx! {
        div { class: "overlay", onclick: move |_| state.modal.set(None),
            div { class: "dialog", onclick: move |e| e.stop_propagation(),
                div { class: "dialog-header",
                    h2 { {t("call.switch_title")} }
                    IconButton { icon: Icon::X, size: 18, onclick: move |_| state.modal.set(None) }
                }
                p { class: "muted", "{t(\"call.switch_text_1\")} „{current}“{t(\"call.switch_text_2\")} „{name}“ {t(\"call.switch_text_3\")}" }
                div { class: "check-row", onclick: move |_| dont_ask.toggle(),
                    div { class: if *dont_ask.read() { "checkbox on" } else { "checkbox" },
                        if *dont_ask.read() { Svg { icon: Icon::Check, size: 13 } }
                    }
                    span { {t("call.dont_ask_again")} }
                }
                div { class: "dialog-actions",
                    button { class: "button ghost", onclick: move |_| state.modal.set(None), {t("common.cancel")} }
                    button { class: "button primary", autofocus: "true", onclick: switch, {t("call.switch_action")} }
                }
            }
        }
    }
}

/// A voice channel: its call (or who is there while not connected), with
/// its chat at the side when opened.
#[component]
pub fn VoiceArea(channel: ChannelId) -> Element {
    let state = use_context::<AppState>();
    let in_call = state.call.read().as_ref().is_some_and(|c| c.channel == channel);
    let chat = *state.voice_chat.read();
    rsx! {
        div { class: if in_call { "voice-area night-room" } else { "voice-area" },
            if in_call {
                CallView {}
            } else {
                VoiceIdle { channel }
            }
            if chat {
                div { class: "voice-chat-panel", style: "width: {super::resize::width(&state, super::resize::Pane::VoiceChat)}px;",
                    for c in [channel] {
                        super::chat_view::ChatView { key: "{c}", channel: c, side: true }
                    }
                    // Last: Blitz paints and hit-tests later siblings over it otherwise.
                    super::resize::ResizeHandle { pane: super::resize::Pane::VoiceChat }
                }
            }
        }
    }
}

/// A voice channel you aren't connected to (connecting, or only reading its chat).
#[component]
fn VoiceIdle(channel: ChannelId) -> Element {
    let state = use_context::<AppState>();
    let name = state.channel_name(channel);
    let present = state.voice.read().get(&channel).cloned().unwrap_or_default();
    let connecting = *state.connecting.read() == Some(channel);
    rsx! {
        div { class: "join",
            div { class: "join-card",
                div { class: "join-icon", Svg { icon: Icon::Volume, size: 34 } }
                h2 { "{name}" }
                if present.is_empty() {
                    p { class: "muted", {t("call.nobody_here")} }
                } else {
                    div { class: "join-present",
                        for p in present.iter() {
                            Avatar { key: "{p.user_id}", name: state.username(p.user_id), id: Some(p.user_id), size: 32 }
                        }
                    }
                    p { class: "muted", "{present.len()} {t(\"call.people_here\")}" }
                }
                button {
                    class: if connecting { "button primary large busy" } else { "button primary large" },
                    onclick: move |_| join_channel(state, channel),
                    if connecting { {t("call.connecting")} } else { {t("call.join")} }
                }
            }
        }
    }
}

fn owns_call(current: &CallState, channel: ChannelId, ticket: &std::rc::Weak<RefCell<Option<VoiceCall>>>) -> bool {
    current.channel == channel && ticket.ptr_eq(&Rc::downgrade(&current.call))
}

async fn connect(mut state: AppState, channel: ChannelId, engine: sivryn_media::AudioEngine) -> Result<(), String> {
    if state.connecting.peek().is_some() || state.session.peek().is_none() {
        return Err(t("call.busy").into());
    }
    state.voice_reconnecting.set(false);
    state.connecting.set(Some(channel));
    let result = connect_inner(state, channel, engine).await;
    state.connecting.set(None);
    result
}

async fn connect_inner(
    mut state: AppState,
    channel: ChannelId,
    engine: sivryn_media::AudioEngine,
) -> Result<(), String> {
    let Some(s) = state.session.cloned() else { return Ok(()) };
    if let Some(old) = state.call.take() {
        leave(old).await;
    }
    #[cfg(feature = "ice-tcp")]
    let (join, route) = if sivryn_client_core::pilot::direct_enabled() {
        (s.api.join_voice(channel).await.map_err(|e| e.to_string())?, sivryn_media::CallRoute::default())
    } else {
        let bridge = sivryn_client_core::pilot::MediaBridge::start(0).await.map_err(|e| e.to_string())?;
        let ticket = s.api.join_voice_via(channel, &bridge).await.map_err(|e| e.to_string())?;
        (ticket, sivryn_media::CallRoute::strict(bridge.marker(), bridge))
    };
    #[cfg(not(feature = "ice-tcp"))]
    let (join, route) =
        (s.api.join_voice(channel).await.map_err(|e| e.to_string())?, sivryn_media::CallRoute::default());
    let media_key = if join.e2ee {
        if !chat::ensure_group(&s, channel).await? {
            return Err(t("call.waiting_for_key").into());
        }
        Some(s.mls.borrow().media_key(channel).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let voices = engine.clone();
    let (mut call, mut events) =
        VoiceCall::join_routed(&join, media_key, engine, route).await.map_err(|e| e.to_string())?;
    // Never attach microphone audio until the current mute/AFK policy is known.
    call.set_muted(true);
    if state.session.peek().as_ref().is_none_or(|current| current.api.token() != s.api.token()) {
        call.leave().await;
        return Err(t("call.disconnected").into());
    }
    if let Err(e) = call.enable_microphone().await {
        state.report(Err(format!("{}: {e}", t("call.mic_unavailable"))));
    }
    if state.session.peek().as_ref().is_none_or(|current| current.api.token() != s.api.token()) {
        call.leave().await;
        return Err(t("call.disconnected").into());
    }
    // The AFK channel keeps the microphone off.
    let silenced = *state.muted.peek() || *state.deafened.peek() || state.is_afk_channel(channel);
    call.set_muted(silenced);
    let deafened = *state.deafened.peek();
    if deafened {
        call.set_deafened(true);
    }

    let identity = call.identity();
    let me = Participant {
        identity: identity.clone(),
        name: s.user.username.clone(),
        muted: silenced,
        deafened,
        sharing: false,
    };
    let active = Rc::new(RefCell::new(Some(call)));
    let ticket = Rc::downgrade(&active);
    let speaker_ticket = ticket.clone();
    state.call.set(Some(CallState {
        channel,
        join,
        call: active,
        share: Rc::new(RefCell::new(None)),
        share_audio: Rc::new(RefCell::new(None)),
        camera: Rc::new(RefCell::new(None)),
        identity,
        participants: vec![me],
        feeds: Vec::new(),
        speakers: Vec::new(),
        sharing: false,
        camera_on: false,
        focus: None,
        auto_focus: true,
        strip_hidden: false,
        dm_chat_hidden: false,
    }));
    spawn_forever(state.refresh_voice());

    // Who is speaking, from the audio itself: your own voice detection and
    // the voices being played. The server's report lags by half a second.
    let me = state.call.peek().as_ref().map(|c| c.identity.clone()).unwrap_or_default();
    spawn_forever(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            let mut now = voices.speaking();
            if voices.transmitting() {
                now.push(me.clone());
            }
            now.sort();
            let changed = match state.call.peek().as_ref() {
                Some(c) if owns_call(c, channel, &speaker_ticket) => c.speakers != now,
                _ => break,
            };
            if changed && let Some(c) = state.call.write().as_mut() {
                c.speakers = now;
            }
        }
    });

    spawn_forever(async move {
        let mut recovering = false;
        loop {
            let event = events.recv().await.unwrap_or(CallEvent::Disconnected);
            // Look up names before taking the write lock on the call.
            let joined_name = match &event {
                CallEvent::ParticipantJoined { identity, name } => {
                    Some(identity.parse().ok().map(|id| state.username(id)).unwrap_or_else(|| name.clone()))
                }
                _ => None,
            };
            let mut call = state.call.write();
            let Some(c) = call.as_mut().filter(|c| owns_call(c, channel, &ticket)) else { break };
            match event {
                CallEvent::VideoAdded(feed) => {
                    if feed.source == TrackSource::Screenshare && feed.participant != c.identity {
                        c.focus = Some(Focus::Screen(feed.track_sid.clone()));
                        c.strip_hidden = true;
                    }
                    c.feeds.push(feed);
                }
                CallEvent::VideoRemoved { track_sid } => {
                    c.feeds.retain(|f| f.track_sid != track_sid);
                    if c.focus == Some(Focus::Screen(track_sid.clone())) {
                        c.focus = None;
                    }
                }
                CallEvent::ParticipantJoined { identity, .. } => {
                    if !c.participants.iter().any(|p| p.identity == identity) {
                        let name = joined_name.unwrap_or_default();
                        c.participants.push(Participant {
                            identity,
                            name,
                            muted: false,
                            deafened: false,
                            sharing: false,
                        });
                    }
                }
                CallEvent::ParticipantLeft { identity } => c.participants.retain(|p| p.identity != identity),
                CallEvent::MuteChanged { identity, muted } => {
                    if let Some(p) = c.participants.iter_mut().find(|p| p.identity == identity) {
                        p.muted = muted;
                    }
                }
                CallEvent::DeafenChanged { identity, deafened } => {
                    if let Some(p) = c.participants.iter_mut().find(|p| p.identity == identity) {
                        p.deafened = deafened;
                    }
                }
                CallEvent::ShareChanged { identity, sharing } => {
                    if let Some(p) = c.participants.iter_mut().find(|p| p.identity == identity) {
                        p.sharing = sharing;
                    }
                }
                CallEvent::Reconnecting => {
                    drop(call);
                    state.voice_reconnecting.set(true);
                    if !recovering {
                        state.toasts.write().retain(|tst| tst.text != t("call.restored"));
                        state.toast(t("call.recovering"), false);
                    }
                    recovering = true;
                }
                CallEvent::Reconnected => {
                    drop(call);
                    state.voice_reconnecting.set(false);
                    if recovering {
                        state.toasts.write().retain(|tst| tst.text != t("call.recovering"));
                        state.toast(t("call.restored"), false);
                    }
                    recovering = false;
                }
                CallEvent::Disconnected => {
                    drop(call);
                    hang_up(state);
                    state.toast(t("call.disconnected"), true);
                    break;
                }
            }
        }
    });
    Ok(())
}

pub async fn leave(call: CallState) {
    let camera = call.camera.borrow_mut().take();
    if let Some(camera) = camera {
        camera.stop().await;
    }
    let audio = call.share_audio.borrow_mut().take();
    if let Some(audio) = audio {
        audio.stop().await;
    }
    let share = call.share.borrow_mut().take();
    if let Some(share) = share {
        share.stop().await;
    }
    let vc = call.call.borrow_mut().take();
    if let Some(vc) = vc {
        vc.leave().await;
    }
}

pub fn hang_up(mut state: AppState) {
    if let Some(call) = state.call.take() {
        state.toasts.write().retain(|item| item.text != t("call.recovering") && item.text != t("call.restored"));
        // The old engine must finish detaching before another join uses it.
        state.connecting.set(Some(call.channel));
        spawn_forever(async move {
            leave(call).await;
            state.connecting.set(None);
            state.refresh_voice().await;
        });
    }
}

pub fn stop_share(mut state: AppState) {
    let parts = state.call.write().as_mut().map(|c| {
        c.sharing = false;
        if let Some(share) = c.share.borrow().as_ref() {
            let sid = share.preview.track_sid.clone();
            c.feeds.retain(|f| f.track_sid != sid);
        }
        let me = c.identity.clone();
        if let Some(p) = c.participants.iter_mut().find(|p| p.identity == me) {
            p.sharing = false;
        }
        (c.share.borrow_mut().take(), c.share_audio.borrow_mut().take())
    });
    if let Some((share, audio)) = parts {
        if share.is_some() {
            super::use_services_engine().play(Sound::ShareStop);
        }
        spawn_forever(async move {
            if let Some(audio) = audio {
                audio.stop().await;
            }
            if let Some(share) = share {
                share.stop().await;
            }
        });
    }
}

pub fn toggle_camera(mut state: AppState) {
    let Some(c) = state.call.cloned() else { return };
    if c.camera_on {
        let camera = c.camera.borrow_mut().take();
        if let Some(call) = state.call.write().as_mut() {
            call.camera_on = false;
            if let Some(cam) = &camera {
                let sid = cam.preview.track_sid.clone();
                call.feeds.retain(|f| f.track_sid != sid);
            }
        }
        if let Some(camera) = camera {
            spawn_forever(camera.stop());
        }
        return;
    }
    let Some(room) = c.call.borrow().as_ref().map(|vc| vc.room.clone()) else { return };
    let video = state.settings.peek().video.clone();
    let limits = c.join.camera.clone();
    if let Some(call) = state.call.write().as_mut() {
        call.camera_on = true;
    }
    spawn_forever(async move {
        match CameraShare::start(room, video.camera.as_deref(), video.camera_quality, &limits).await {
            Ok(camera) => {
                let preview = camera.preview.clone();
                *c.camera.borrow_mut() = Some(camera);
                if let Some(call) = state.call.write().as_mut() {
                    call.feeds.push(preview);
                }
            }
            Err(e) => {
                if let Some(call) = state.call.write().as_mut() {
                    call.camera_on = false;
                }
                let reason = match e {
                    sivryn_media::MediaError::NoCamera => t("video.no_camera").to_string(),
                    sivryn_media::MediaError::NoMediaFoundation => t("video.no_mf").to_string(),
                    other => other.to_string(),
                };
                state.report(Err(format!("{}: {reason}", t("call.camera_failed"))));
            }
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceProtection {
    E2ee,
    TransportOnly,
    Unconfirmed,
    Reconnecting,
}

// The ticket describes room policy, not the state of the local media engine.
fn voice_protection(ticket: bool, enabled: Option<bool>, reconnecting: bool) -> VoiceProtection {
    match (ticket, enabled) {
        _ if reconnecting => VoiceProtection::Reconnecting,
        (true, Some(true)) => VoiceProtection::E2ee,
        (false, Some(false)) => VoiceProtection::TransportOnly,
        _ => VoiceProtection::Unconfirmed,
    }
}

#[component]
fn VoiceProtectionBadge(status: VoiceProtection) -> Element {
    let label = match status {
        VoiceProtection::E2ee => t("call.e2ee"),
        VoiceProtection::TransportOnly => t("call.transport_only"),
        VoiceProtection::Unconfirmed => t("call.protection_unknown"),
        VoiceProtection::Reconnecting => t("net.rejoin"),
    };
    let voice = t("net.voice");
    rsx! {
        div {
            class: if status == VoiceProtection::E2ee { "voice-protection e2ee-badge" } else { "voice-protection" },
            style: "display:flex; align-items:center; align-self:center; flex-shrink:0; padding:3px 8px; font-size:13px;",
            if status == VoiceProtection::E2ee { Svg { icon: Icon::ShieldCheck, size: 14 } }
            "{voice}: {label}"
        }
    }
}

/// The call grid with controls. `compact` is the version beside a DM's chat.
#[component]
pub fn CallView(#[props(default)] compact: bool) -> Element {
    let mut state = use_context::<AppState>();
    let call = state.call.read();
    let Some(c) = call.as_ref() else { return rsx! {} };
    let name = state.channel_name(c.channel);
    let enabled = c.call.borrow().as_ref().map(|vc| vc.room.e2ee_manager().enabled());
    let protection = voice_protection(c.join.e2ee, enabled, *state.voice_reconnecting.read());

    // One screen share or participant can be shown large; the rest go into
    // a strip below (which can be hidden).
    let screens: Vec<VideoFeed> = c.feeds.iter().filter(|f| f.source == TrackSource::Screenshare).cloned().collect();
    let focus = c
        .focus
        .clone()
        .filter(|f| match f {
            Focus::Screen(sid) => screens.iter().any(|s| &s.track_sid == sid),
            Focus::User(id) => c.participants.iter().any(|p| &p.identity == id),
        })
        // Others' screens come up large by themselves, your own preview doesn't.
        .or_else(|| {
            screens
                .iter()
                .find(|s| s.participant != c.identity)
                .filter(|_| c.auto_focus)
                .map(|s| Focus::Screen(s.track_sid.clone()))
        });
    let participants = c.participants.clone();
    let speakers = c.speakers.clone();
    let cameras: Vec<VideoFeed> = c.feeds.iter().filter(|f| f.source == TrackSource::Camera).cloned().collect();
    let strip_hidden = c.strip_hidden;
    let (sharing, camera_on) = (c.sharing, c.camera_on);
    // Every tile in one keyed list with the focused one first: a tile that
    // moves between the big spot and the strip is moved, not rebuilt
    // (rebuilding video surfaces made quick focus changes get lost).
    let mut tiles: Vec<StageTile> = screens.iter().cloned().map(StageTile::Screen).collect();
    tiles.extend(participants.iter().cloned().map(StageTile::Person));
    if let Some(i) = tiles.iter().position(|t| Some(t.focus()) == focus) {
        let big = tiles.remove(i);
        tiles.insert(0, big);
    }
    drop(call);
    let muted = *state.muted.read() || *state.deafened.read() || state.in_afk_channel();
    let deafened = *state.deafened.read();

    rsx! {
        div { class: if compact { "call compact" } else { "call" },
            if !compact {
            header { class: "topbar",
                span { class: "topbar-title", "{name}" }
                span { class: "topbar-spacer" }
                super::mixer::RoomTools { private: false }
            }
            }
            // Both layouts, including a solo call where the mixer is absent.
            VoiceProtectionBadge { status: protection }
            div { class: if focus.is_some() { "stage focus" } else { "stage" },
                div {
                    class: match (focus.is_some(), strip_hidden) {
                        (true, true) => "stage-tiles focus strip-hidden",
                        (true, false) => "stage-tiles focus",
                        _ => "stage-tiles",
                    },
                    // First in the flow, so it sits above the (centred) strip.
                    if focus.is_some() {
                        div { class: "strip-toggle-row",
                            div { class: "strip-toggle",
                                onclick: move |_| {
                                    if let Some(c) = state.call.write().as_mut() {
                                        c.strip_hidden = !c.strip_hidden;
                                    }
                                },
                                if strip_hidden { Svg { icon: Icon::ChevronDown, size: 14 } } else { Svg { icon: Icon::ChevronRight, size: 14 } }
                                if strip_hidden { {t("call.show_members")} } else { {t("call.hide_members")} }
                            }
                        }
                    }
                    for (i, tile) in tiles.into_iter().enumerate() {
                        {
                            let big = focus.is_some() && i == 0;
                            let in_strip = focus.is_some() && i > 0;
                            match tile {
                                StageTile::Screen(feed) => rsx! {
                                    if !(in_strip && strip_hidden) {
                                        VideoTile { key: "{feed.track_sid}", feed: feed.clone(), large: big }
                                    }
                                },
                                StageTile::Person(p) => rsx! {
                                    if !(in_strip && strip_hidden) {
                                        ParticipantTile {
                                            key: "{p.identity}",
                                            camera: cameras.iter().find(|f| f.participant == p.identity).cloned(),
                                            speaking: speakers.contains(&p.identity),
                                            participant: p,
                                            large: big,
                                            strip: in_strip,
                                        }
                                    }
                                },
                            }
                        }
                    }
                }
            }
            super::mixer::Mixer {}
            div { class: "controls night-controls",
                button {class: if muted {"night-btn night-alert"}else{"night-btn"},title:if muted {t("call.unmute")}else{t("call.mute")},onclick:move |_|state.set_muted(!muted),
                    Svg{icon:if muted{Icon::MicOff}else{Icon::Mic},size:17} {t("mix.mic")}
                }
                button {class: if deafened {"night-btn night-alert"}else{"night-btn"},title:if deafened {t("call.undeafen")}else{t("call.deafen")},onclick:move |_|state.set_deafened(!deafened),
                    Svg{icon:if deafened{Icon::HeadphonesOff}else{Icon::Headphones},size:17} {t("mix.sound")}
                }
                IconButton { icon: if camera_on{Icon::Video}else{Icon::VideoOff},class:if camera_on{"active"}else{""},title:if camera_on{t("call.camera_off")}else{t("call.camera_on")},onclick:move |_|toggle_camera(state) }
                if sharing {
                    button {class:"night-btn night-stop",onclick:move |_|stop_share(state),Svg{icon:Icon::MonitorOff,size:17} {t("call.stop_share")}}
                }else{
                    button {class:"night-btn night-share",onclick:move |_|state.modal.set(Some(Modal::PickScreen)),Svg{icon:Icon::MonitorUp,size:17} {t("call.share")}}
                }
                button {class:"night-btn night-leave",title:t("call.leave"),onclick:move |_|hang_up(state),Svg{icon:Icon::PhoneOff,size:18} {t("mix.leave")}}
            }
        }
    }
}

/// A tile on the call stage.
#[derive(Clone, PartialEq)]
enum StageTile {
    Screen(VideoFeed),
    Person(Participant),
}

impl StageTile {
    fn focus(&self) -> Focus {
        match self {
            StageTile::Screen(feed) => Focus::Screen(feed.track_sid.clone()),
            StageTile::Person(p) => Focus::User(p.identity.clone()),
        }
    }
}

/// A participant: their camera if it's on, otherwise their avatar.
#[component]
fn ParticipantTile(
    participant: Participant,
    camera: Option<VideoFeed>,
    speaking: bool,
    large: bool,
    #[props(default)] strip: bool,
) -> Element {
    let state = use_context::<AppState>();
    let call_channel = state.call.read().as_ref().map(|c| c.channel);
    let id: Option<sivryn_client_core::protocol::UserId> = participant.identity.parse().ok();
    let class = match (large, camera.is_some()) {
        (true, true) => "tile participant large has-video",
        (true, false) => "tile participant large",
        (false, true) => "tile participant has-video",
        (false, false) => "tile participant",
    };
    // A camera tile takes the video's shape, so no grey bars remain beside it.
    let aspect = use_video_aspect(camera.clone());
    let style = match (aspect, large) {
        (Some(a), false) => format!("width: auto; aspect-ratio: {a:.4};"),
        _ => String::new(),
    };
    let (identity, sharing) = (participant.identity.clone(), participant.sharing);
    // The name on this server (nickname or display name).
    let name = id
        .map(|id| state.display_name_in(call_channel.and_then(|c| state.guild_of(c)), id))
        .unwrap_or(participant.name.clone());
    let open_menu = move |e: MouseEvent| {
        let Some(user) = id else { return };
        let p = e.client_coordinates();
        let guild = call_channel.and_then(|c| state.guild_of(c));
        let mut items = super::menu::user_items(state, user, guild, call_channel);
        if sharing && Some(user) != state.me() {
            items.insert(
                items.iter().position(|i| matches!(i, super::MenuItem::Check { .. })).unwrap_or(items.len()),
                super::MenuItem::Volume { label: t("call.stream_volume").into(), key: screen_volume_key(&identity) },
            );
        }
        super::menu::open(state, p.x, p.y, items);
    };

    let focus_key = Focus::User(participant.identity.clone());
    let (hovered, mark) = super::widgets::use_hover();
    let camera_sid = camera.as_ref().map(|f| f.track_sid.clone());
    rsx! {
        div { class: "{class}", style: "{style}",
            onmousemove: mark,
            // Left click shows this person large (again: back to the grid).
            onclick: move |_| toggle_focus(state, focus_key.clone()),
            onmousedown: move |e| {
                if super::menu::right_click(&e).is_some() {
                    open_menu(e);
                }
            },
            match camera {
                Some(feed) => rsx! { VideoCanvas { key: "{feed.track_sid}", feed } },
                None => rsx! {
                    div { class: "tile-avatar",
                        Avatar { name: name.clone(), id, size: if large { 160 } else if strip { 64 } else { 96 }, speaking }
                    }
                },
            }
            div { class: "name-tag",
                if participant.deafened {
                    span { class: "tag-muted", Svg { icon: Icon::HeadphonesOff, size: 13 } }
                } else if participant.muted {
                    span { class: "tag-muted", Svg { icon: Icon::MicOff, size: 13 } }
                }
                span { "{name}" }
                if participant.sharing {
                    span { class: "live-badge", {t("share.live")} }
                }
            }
            if let (true, Some(sid)) = (hovered, camera_sid) {
                div { class: "tile-controls", FullscreenButton { sid } }
            }
            // A ring over the picture; a background or inset shadow was
            // hidden behind the video or showed as a green fill.
            if speaking {
                div { class: "speaking-ring" }
            }
        }
    }
}

/// The width-to-height ratio of a camera's picture, once frames arrive.
pub(super) fn use_video_aspect(camera: Option<VideoFeed>) -> Option<f32> {
    let mut current = use_signal(|| camera.clone());
    if *current.peek() != camera {
        current.set(camera);
    }
    let mut aspect = use_signal(|| None::<f32>);
    use_future(move || async move {
        loop {
            let now = current.peek().as_ref().and_then(|feed| {
                feed.frames.borrow().as_ref().filter(|f| f.height > 0).map(|f| f.width as f32 / f.height as f32)
            });
            let changed = match (*aspect.peek(), now) {
                (Some(old), Some(new)) => (old - new).abs() > 0.01,
                (old, new) => old.is_some() != new.is_some(),
            };
            if changed {
                aspect.set(now);
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    });
    *aspect.read()
}

/// The volume of someone's stream sound (their screen's audio), 0–200 %.
/// The speaker mutes it; hovering it shows a slider above it, or `inline`
/// next to it (the fullscreen bar has the room).
#[component]
pub(super) fn StreamVolume(identity: String, #[props(default)] inline: bool) -> Element {
    let state = use_context::<AppState>();
    // A drag keeps the pop-up open when the pointer leaves it.
    let mut dragging = use_signal(|| false);
    let key = screen_volume_key(&identity);
    let (value, muted) = {
        let s = state.settings.read();
        (s.volumes.get(&key).copied().unwrap_or(1.0), s.muted_users.contains(&key))
    };
    let max = sivryn_media::audio::volume_limit(&key);
    let toggle = {
        let key = key.clone();
        move |e: MouseEvent| {
            e.stop_propagation();
            let key = key.clone();
            state.update_settings(|s| {
                if !s.muted_users.remove(&key) {
                    s.muted_users.insert(key);
                }
            });
        }
    };
    // Show the saved level, but only the speaker button can clear mute.
    let set = move |v: f32| {
        dragging.set(true);
        state.update_settings(|s| s.set_participant_volume(&key, v));
    };
    let slider = rsx! {
        super::widgets::Slider {
            value,
            min: 0.0,
            max,
            steps: (max * 20.0) as u32,
            vertical: !inline,
            onchange: set,
            onrelease: move |_| dragging.set(false),
        }
    };
    let speaker = rsx! {
        div { class: "icon-button", title: t("call.stream_volume"), onclick: toggle,
            if muted || value <= 0.0 { Svg { icon: Icon::VolumeX, size: 16 } } else { Svg { icon: Icon::Volume, size: 16 } }
        }
    };
    let percent = (value * 100.0).round();
    if inline {
        return rsx! {
            div { class: "stream-volume inline", onclick: move |e| e.stop_propagation(),
                {speaker}
                div { class: "stream-volume-slider", {slider} }
                span { class: "stream-volume-value", "{percent} %" }
            }
        };
    }
    rsx! {
        div {
            class: if *dragging.read() { "volume-hover open" } else { "volume-hover" },
            onclick: move |e| e.stop_propagation(),
            div { class: "volume-pop", {slider} }
            {speaker}
        }
    }
}

/// Always visible on screen shares; appears on hover for cameras.
#[component]
fn FullscreenButton(sid: String) -> Element {
    let state = use_context::<AppState>();
    rsx! {
        div {
            class: "tile-fullscreen",
            title: t("media.fullscreen"),
            onclick: move |e| {
                e.stop_propagation();
                super::fullscreen::open(state, super::fullscreen::FullView::Feed(sid.clone()));
            },
            Svg { icon: Icon::Maximize, size: 16 }
        }
    }
}

/// Shows a tile large, or goes back to the grid when it already is.
fn toggle_focus(mut state: AppState, key: Focus) {
    if let Some(c) = state.call.write().as_mut() {
        let current = c.focus.clone().or_else(|| {
            c.feeds
                .iter()
                .find(|f| f.source == TrackSource::Screenshare)
                .filter(|_| c.auto_focus)
                .map(|f| Focus::Screen(f.track_sid.clone()))
        });
        if current.as_ref() == Some(&key) {
            c.focus = None;
            c.auto_focus = false;
        } else {
            c.focus = Some(key);
        }
    }
}

/// Zoom steps for a screen share (mouse wheel over the large tile).
const ZOOM_STEPS: [f32; 6] = [1.0, 1.5, 2.0, 3.0, 4.0, 6.0];
/// Width of the overview in the corner while zoomed (CSS pixels).
const MINIMAP_WIDTH: f32 = 200.0;

static NEXT_ZOOM_TARGET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// The zoomable tile under the mouse, which takes wheel notches.
static ZOOM_TARGET: std::sync::Mutex<Option<(u64, tokio::sync::mpsc::UnboundedSender<f64>)>> =
    std::sync::Mutex::new(None);

/// The window's wheel handler: zooms the screen share under the mouse.
pub fn wheel_zoom(notches: f64) -> bool {
    let target = ZOOM_TARGET.lock().unwrap_or_else(|e| e.into_inner());
    target.as_ref().is_some_and(|(_, tx)| tx.send(notches).is_ok())
}

fn set_zoom_target(id: u64, target: Option<&tokio::sync::mpsc::UnboundedSender<f64>>) {
    let mut current = ZOOM_TARGET.lock().unwrap_or_else(|e| e.into_inner());
    match target {
        Some(tx) if current.as_ref().is_none_or(|(i, _)| *i != id) => *current = Some((id, tx.clone())),
        None if current.as_ref().is_some_and(|(i, _)| *i == id) => *current = None,
        _ => {}
    }
}

/// The next zoom step up (notches > 0) or down.
fn step_zoom(zoom: f32, notches: f64) -> f32 {
    let at = ZOOM_STEPS.iter().rposition(|z| *z <= zoom + 1e-3).unwrap_or(0);
    let next = if notches > 0.0 { (at + 1).min(ZOOM_STEPS.len() - 1) } else { at.saturating_sub(1) };
    ZOOM_STEPS[next]
}

/// Dragging the frame in the overview.
#[derive(Clone, Copy)]
struct MinimapDrag {
    view: Signal<View>,
    /// Where the drag started (client coordinates) and the centre then.
    start: (f64, f64),
    centre: (f32, f32),
    /// The overview's size in CSS pixels.
    size: (f32, f32),
}

thread_local! {
    static MINIMAP_DRAG: std::cell::Cell<Option<MinimapDrag>> = const { std::cell::Cell::new(None) };
}

/// Called by the window root on every mouse move: moves a dragged frame.
pub fn minimap_pointer_move(e: &MouseEvent) {
    MINIMAP_DRAG.with(|d| {
        let Some(MinimapDrag { mut view, start, centre, size }) = d.get() else { return };
        // The button was let go somewhere else.
        if e.held_buttons().is_empty() {
            d.set(None);
            return;
        }
        let p = e.client_coordinates();
        let dx = (p.x - start.0) as f32 / size.0;
        let dy = (p.y - start.1) as f32 / size.1;
        let mut next = *view.peek();
        next.centre = (centre.0 + dx, centre.1 + dy);
        // Keep the centre where the frame stays inside the picture.
        let ((u0, v0), (u1, v1)) = next.bounds();
        next.centre = ((u0 + u1) / 2.0, (v0 + v1) / 2.0);
        if next != *view.peek() {
            view.set(next);
        }
    });
}

/// Called by the window root when the mouse button is released.
pub fn minimap_pointer_up() {
    MINIMAP_DRAG.with(|d| d.set(None));
}

#[component]
pub(super) fn WaitingForScreen() -> Element {
    let mut delayed = use_signal(|| false);
    use_future(move || async move {
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        delayed.set(true);
    });
    let label = if delayed() { t("share.no_picture") } else { t("share.wait") };
    rsx! {div { class: "screen-wait", "{label}" }}
}

#[component]
fn VideoTile(feed: VideoFeed, large: bool) -> Element {
    let state = use_context::<AppState>();
    let guild = state.call.read().as_ref().and_then(|c| state.guild_of(c.channel));
    let name = feed.participant.parse().map(|id| state.display_name_in(guild, id)).unwrap_or(feed.participant.clone());
    let sid = feed.track_sid.clone();
    let full_sid = feed.track_sid.clone();
    let feed_owner = feed.participant.clone();
    let own_identity = state.me().map(|id| id.to_string());
    let (hovered, mark) = super::widgets::use_hover();

    // Zoom (wheel over the large tile) and the shown part, shared with the
    // video surface.
    let mut view = use_signal(View::default);
    let shared = use_hook(SharedView::default);
    let zoom_id = use_hook(|| NEXT_ZOOM_TARGET.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let zoom_tx = use_hook(|| {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<f64>();
        spawn(async move {
            while let Some(notches) = rx.recv().await {
                let mut next = *view.peek();
                next.zoom = step_zoom(next.zoom, notches);
                if next != *view.peek() {
                    view.set(next);
                }
            }
        });
        tx
    });
    if !large && *view.peek() != View::default() {
        view.set(View::default());
    }
    set_zoom_target(zoom_id, (hovered && large).then_some(&zoom_tx));
    use_drop(move || set_zoom_target(zoom_id, None));
    let current = *view.read();
    if shared.set(current) {
        blitz_shell::canvas_frames::request_frame();
    }
    let received = use_video_aspect(Some(feed.clone()));
    let aspect = received.unwrap_or(16.0 / 9.0);
    let (map_w, map_h) = (MINIMAP_WIDTH, MINIMAP_WIDTH / aspect);
    let ((u0, v0), (u1, v1)) = current.bounds();
    let frame_style = format!(
        "left: {:.1}px; top: {:.1}px; width: {:.1}px; height: {:.1}px;",
        u0 * map_w,
        v0 * map_h,
        (u1 - u0) * map_w,
        (v1 - v0) * map_h
    );
    let minimap_feed = feed.clone();

    rsx! {
        div {
            class: if large { "tile screen large" } else { "tile screen" },
            onmousemove: mark,
            onclick: move |_| {
                if large { super::fullscreen::open(state, super::fullscreen::FullView::Feed(sid.clone())); }
                else { toggle_focus(state, Focus::Screen(sid.clone())); }
            },
            VideoCanvas { feed: feed.clone(), view: Some(shared.clone()) }
            if received.is_none() {
                WaitingForScreen {key: "{feed.track_sid}"}
            }
            div { class: "name-tag",
                Svg { icon: Icon::Monitor, size: 13 }
                span { "{name}" }
            }
            div { class: "tile-controls",
                    // The sound of someone else's stream (one's own isn't played).
                    if Some(feed_owner.as_str()) != own_identity.as_deref() {
                        StreamVolume { identity: feed_owner.clone() }
                    }
                FullscreenButton { sid: full_sid }
            }
            // While zoomed: the whole picture with a frame for the shown part,
            // which can be dragged around.
            if current.zoom > 1.0 {
                div {
                    class: "minimap",
                    style: "width: {map_w:.0}px; height: {map_h:.0}px;",
                    onclick: move |e| e.stop_propagation(),
                    onmousedown: move |e| {
                        e.stop_propagation();
                        let p = e.client_coordinates();
                        let centre = view.peek().centre;
                        let drag = MinimapDrag { view, start: (p.x, p.y), centre, size: (map_w, map_h) };
                        MINIMAP_DRAG.with(|d| d.set(Some(drag)));
                    },
                    VideoCanvas { feed: minimap_feed }
                    div { class: "minimap-frame", style: "{frame_style}" }
                    div { class: "minimap-zoom", "{current.zoom}×" }
                }
            }
        }
    }
}

#[component]
fn VideoCanvas(feed: VideoFeed, #[props(default)] view: Option<SharedView>) -> Element {
    let frames = feed.frames.clone();
    let paint_source = use_wgpu(move || match view {
        Some(view) => VideoSurface::new(frames).with_view(view),
        None => VideoSurface::new(frames),
    });
    rsx! {
        canvas { class: "video", "src": "{paint_source}" }
    }
}

#[component]
pub fn ScreenPicker() -> Element {
    let mut state = use_context::<AppState>();
    let services = use_context::<Services>();
    let sources = use_hook(list_sources);
    // Live thumbnails while the picker is open (dropped with it).
    let previews = use_hook({
        let sources = sources.clone();
        move || Rc::new(SourcePreviews::start(&sources))
    });
    let video = state.settings.read().video.clone();
    let mut starting = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    // The picker stays open until the share has started; closing it earlier
    // would cancel the task spawned here.
    let pick = use_callback(move |source: ScreenSource| {
        if *starting.read() {
            return;
        }
        let Some(c) = state.call.cloned() else { return };
        let Some(room) = c.call.borrow().as_ref().map(|vc| vc.room.clone()) else { return };
        let video = state.settings.peek().video.clone();
        let limits = video.screen_limits(&c.join.screen_share);
        let engine = services.engine.clone();
        starting.set(true);
        error.set(None);
        spawn(async move {
            let result = ScreenShare::start(room.clone(), &source, &limits, video.screen_hint).await;
            match result {
                Ok(share) => {
                    tracing::info!(codec = ?share.codec, "screen share started");
                    let preview = share.preview.clone();
                    *c.share.borrow_mut() = Some(share);
                    if let Some(call) = state.call.write().as_mut() {
                        call.feeds.push(preview);
                    }
                    if video.screen_audio {
                        let target = match source.kind {
                            SourceKind::Window => window_process(source.id).map(LoopbackTarget::Process),
                            SourceKind::Screen => Some(LoopbackTarget::AllExcept(std::process::id())),
                        };
                        if let Some(target) = target {
                            match ScreenAudio::start(room, target).await {
                                Ok(audio) => *c.share_audio.borrow_mut() = Some(audio),
                                Err(e) => state.toast(format!("{}: {e}", t("share.audio_failed")), true),
                            }
                        }
                    }
                    if let Some(call) = state.call.write().as_mut() {
                        call.sharing = true;
                        let me = call.identity.clone();
                        if let Some(p) = call.participants.iter_mut().find(|p| p.identity == me) {
                            p.sharing = true;
                        }
                    }
                    engine.play(Sound::ShareStart);
                    starting.set(false);
                    state.modal.set(None);
                }
                Err(e) => {
                    starting.set(false);
                    error.set(Some(e.to_string()));
                }
            }
        });
    });

    let windows_tab = video.share_windows_tab;
    let kind = if windows_tab { SourceKind::Window } else { SourceKind::Screen };
    let shown: Vec<ScreenSource> = sources.iter().filter(|s| s.kind == kind).cloned().collect();
    let quality_label = video.screen_label();

    rsx! {
        div { class: "overlay", onclick: move |_| state.modal.set(None),
            div { class: "dialog share-dialog", onclick: move |e| e.stop_propagation(),
                div { class: "dialog-header",
                    h2 { {t("share.title")} }
                    IconButton { icon: Icon::X, size: 18, onclick: move |_| state.modal.set(None) }
                }
                div { class: "share-tabs",
                    div { class: if !windows_tab { "tab active" } else { "tab" },
                        onclick: move |_| state.update_settings(|s| s.video.share_windows_tab = false),
                        Svg { icon: Icon::Monitor, size: 16 }
                        {t("share.screens")}
                    }
                    div { class: if windows_tab { "tab active" } else { "tab" },
                        onclick: move |_| state.update_settings(|s| s.video.share_windows_tab = true),
                        Svg { icon: Icon::Maximize, size: 16 }
                        {t("share.windows")}
                    }
                }
                // The empty case outside the grid: Blitz counted the empty
                // placeholder as a grid item, which shifted the first row.
                if shown.is_empty() {
                    div { class: "share-grid muted", {t("share.none")} }
                }
                div { class: "share-grid",
                    for source in shown {
                        {
                            let thumb = previews.frames.get(&source.id).cloned();
                            let s2 = source.clone();
                            rsx! {
                                div {
                                    key: "{source.id}",
                                    class: "share-card",
                                    onclick: move |_| pick.call(s2.clone()),
                                    div { class: "share-thumb",
                                        if let Some(frames) = thumb {
                                            FrameCanvas { frames: Frames(frames) }
                                        }
                                    }
                                    div { class: "share-card-title",
                                        if source.kind == SourceKind::Screen {
                                            Svg { icon: Icon::Monitor, size: 14 }
                                        } else {
                                            Svg { icon: Icon::Maximize, size: 14 }
                                        }
                                        span { class: "source-title", "{source.title}" }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "share-options",
                    div { class: "share-option",
                        span { class: "field-label", {t("share.resolution")} }
                        div { class: "segmented",
                            for r in ScreenResolution::ALL {
                                div {
                                    key: "{r:?}",
                                    class: if video.screen_resolution == r { "seg active" } else { "seg" },
                                    onclick: move |_| state.update_settings(|s| s.video.screen_resolution = r),
                                    "{r.label()}"
                                }
                            }
                        }
                    }
                    div { class: "share-option",
                        span { class: "field-label", {t("share.fps")} }
                        div { class: "segmented",
                            for fps in SCREEN_FPS {
                                div {
                                    key: "{fps}",
                                    class: if video.screen_fps == fps { "seg active" } else { "seg" },
                                    onclick: move |_| state.update_settings(|s| s.video.screen_fps = fps),
                                    "{fps} {t(\"units.fps\")}"
                                }
                            }
                        }
                    }
                    div { class: "share-option",
                        span { class: "field-label", {t("share.optimize")} }
                        div { class: "segmented",
                            div {
                                class: if video.screen_hint == ContentHint::Detail { "seg active" } else { "seg" },
                                onclick: move |_| state.update_settings(|s| s.video.screen_hint = ContentHint::Detail),
                                {t("share.detail")}
                            }
                            div {
                                class: if video.screen_hint == ContentHint::Motion { "seg active" } else { "seg" },
                                onclick: move |_| state.update_settings(|s| s.video.screen_hint = ContentHint::Motion),
                                {t("share.motion")}
                            }
                        }
                    }
                    div { class: "share-option inline",
                        Toggle { on: video.screen_audio, onchange: move |v| state.update_settings(|s| s.video.screen_audio = v) }
                        span { {t("share.audio")} }
                    }
                }
                if *starting.read() {
                    div { class: "share-status", div { class: "spinner small" } span { "{t(\"share.starting\")} ({quality_label})" } }
                }
                if let Some(err) = error.read().as_ref() {
                    div { class: "form-error", "{err}" }
                }
            }
        }
    }
}

/// Starts or joins the call in a channel (voice channel or DM), optionally
/// with the camera on.
pub fn start(state: AppState, channel: ChannelId, camera: bool) {
    if state.call.peek().as_ref().is_some_and(|c| c.channel == channel) {
        if camera && !state.call.peek().as_ref().is_some_and(|c| c.camera_on) {
            toggle_camera(state);
        }
        return;
    }
    let engine = super::use_services_engine();
    spawn_forever(async move {
        match connect(state, channel, engine.clone()).await {
            Ok(()) => {
                if camera {
                    toggle_camera(state);
                }
            }
            Err(e) => state.report(Err(e)),
        }
    });
}

/// The call area above a DM's messages: the call itself while connected,
/// otherwise a banner when others are in it.
#[component]
pub fn DmCall(channel: ChannelId) -> Element {
    let state = use_context::<AppState>();
    let in_call = state.call.read().as_ref().is_some_and(|c| c.channel == channel);
    let mut others = use_signal(Vec::<sivryn_client_core::protocol::UserId>::new);
    use_future(move || async move {
        loop {
            if let Some(s) = state.session.cloned()
                && !state.call.peek().as_ref().is_some_and(|c| c.channel == channel)
            {
                let now: Vec<_> = match s.api.channel_voice_state(channel).await {
                    Ok(v) => v.participants.into_iter().map(|p| p.user_id).collect(),
                    Err(_) => Vec::new(),
                };
                if *others.peek() != now {
                    others.set(now);
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });
    if in_call {
        return rsx! { div { class: "dm-call", CallView { compact: true } } };
    }
    let present = others.read().clone();
    if present.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "dm-call-banner",
            div { class: "join-present",
                for u in present.iter() {
                    Avatar { key: "{u}", name: state.username(*u), id: Some(*u), size: 28 }
                }
            }
            span { {t("call.ongoing")} }
            span { class: "topbar-spacer" }
            button { class: "button primary small", onclick: move |_| start(state, channel, false),
                Svg { icon: Icon::Phone, size: 15 }
                {t("call.join")}
            }
        }
    }
}

/// Rings until the call is answered, declined or 30 seconds have passed.
pub fn ring(mut state: AppState) {
    static RINGING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if RINGING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let engine = super::use_services_engine();
    spawn_forever(async move {
        let started = std::time::Instant::now();
        let first = *state.ringing.peek();
        while state.ringing.peek().is_some() && *state.ringing.peek() == first {
            if started.elapsed() > std::time::Duration::from_secs(30) {
                state.ringing.set(None);
                break;
            }
            engine.play(Sound::Ring);
            tokio::time::sleep(std::time::Duration::from_millis(2200)).await;
        }
        RINGING.store(false, std::sync::atomic::Ordering::SeqCst);
    });
}

#[component]
pub fn IncomingCall() -> Element {
    let mut state = use_context::<AppState>();
    let Some((channel, caller)) = *state.ringing.read() else { return rsx! {} };
    let name = state.username(caller);
    let group = state
        .dm(channel)
        .filter(|d| d.channel.kind == sivryn_client_core::protocol::model::ChannelKind::Group)
        .map(|d| state.dm_title(&d));
    let subtitle = match group {
        Some(group) => format!("{} {group}", t("call.incoming_group")),
        None => t("call.incoming").to_string(),
    };

    rsx! {
        div { class: "incoming-call",
            Avatar { name: name.clone(), id: Some(caller), size: 72 }
            div { class: "incoming-name", "{name}" }
            div { class: "muted small", "{subtitle}" }
            div { class: "incoming-actions",
                IconButton { icon: Icon::PhoneOff, class: "control danger", title: t("call.decline"), onclick: move |_| state.ringing.set(None) }
                IconButton {
                    icon: Icon::Video,
                    class: "control accept",
                    title: t("call.accept_video"),
                    onclick: move |_| {
                        state.ringing.set(None);
                        state.open_channel(channel);
                        start(state, channel, true);
                    },
                }
                IconButton {
                    icon: Icon::Phone,
                    class: "control accept",
                    title: t("call.accept"),
                    onclick: move |_| {
                        state.ringing.set(None);
                        state.open_channel(channel);
                        start(state, channel, false);
                    },
                }
            }
        }
    }
}

/// Milliseconds since the last keyboard or mouse input anywhere.
#[cfg(windows)]
fn idle_ms() -> u64 {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: plain query into a correctly sized struct.
    if unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        // SAFETY: no arguments.
        u64::from(unsafe { GetTickCount() }.wrapping_sub(info.dwTime))
    } else {
        0
    }
}

#[cfg(not(windows))]
fn idle_ms() -> u64 {
    0
}

/// Moves you to the guild's AFK channel after its timeout without input and
/// without speaking.
pub async fn afk_watch(state: AppState) {
    let engine = super::use_services_engine();
    let mut last_spoke = std::time::Instant::now();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        if engine.transmitting() {
            last_spoke = std::time::Instant::now();
        }
        let Some(channel) = state.call.peek().as_ref().map(|c| c.channel) else { continue };
        let Some(guild) = state.guild_of(channel).and_then(|g| state.guild(g)) else { continue };
        let Some(afk) = guild.afk_channel_id.filter(|afk| *afk != channel) else { continue };
        let timeout = u64::from(guild.afk_timeout_minutes.max(1)) * 60_000;
        if idle_ms() >= timeout && last_spoke.elapsed().as_millis() as u64 >= timeout {
            tracing::info!("idle, moving to the AFK channel");
            match connect(state, afk, engine.clone()).await {
                Ok(()) => state.toast(t("call.moved_afk"), false),
                Err(e) => state.report(Err(e)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(channel: ChannelId) -> CallState {
        let people = [("local", "Саша"), ("B", "Михаил с Северного берега"), ("C", "Лена")];
        CallState {
            channel,
            join: super::super::VoiceJoinResponse {
                channel_id: channel,
                livekit_url: String::new(),
                token: String::new(),
                screen_share: Default::default(),
                camera: Default::default(),
                e2ee: true,
                audio_bitrate: 64000,
            },
            call: Default::default(),
            share: Default::default(),
            share_audio: Default::default(),
            camera: Default::default(),
            identity: "local".into(),
            participants: people
                .into_iter()
                .map(|(i, n)| Participant {
                    identity: i.into(),
                    name: n.into(),
                    muted: false,
                    deafened: false,
                    sharing: i == "B",
                })
                .collect(),
            feeds: vec![],
            speakers: vec!["B".into()],
            sharing: true,
            camera_on: false,
            focus: Some(Focus::User("B".into())),
            auto_focus: true,
            strip_hidden: true,
            dm_chat_hidden: false,
        }
    }

    type TestDoc = dioxus_native::DioxusDocument;
    fn scroll_room() -> (TestDoc, AppState, ChannelId) {
        room_fixture(false)
    }
    fn room_fixture(shell: bool) -> (TestDoc, AppState, ChannelId) {
        use super::super::{Connection, GuildId, GuildWithChannels, UserId};
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        use std::cell::Cell;
        fn panel((ch, handle, shell): (ChannelId, Rc<Cell<Option<AppState>>>, bool)) -> Element {
            let mut state = super::super::use_initial_state(crate::settings::Settings::default);
            use_context_provider(|| state);
            use_hook(move || {
                let g = GuildId::new();
                let user = UserId::new();
                let other = ChannelId::new();
                let group: GuildWithChannels = serde_json::from_value(serde_json::json!({
                    "guild":{"id":g,"name":"Лес","owner_id":user,"created_at":"2026-01-01T00:00:00Z"},
                    "channels":[{"id":ch,"guild_id":g,"name":"Комната","kind":"voice","position":0,"e2ee":true},
                       {"id":other,"guild_id":g,"name":"Другая","kind":"voice","position":1,"e2ee":true}]
                }))
                .unwrap();
                state.guilds.set(vec![group]);
                state.guild.set(Some(g));
                state.channel.set(Some(ch));
                state.voice_chat.set(true);
                state.groups_ready.write().insert(ch);
                state.settings.write().voice_chat_width = 280.0;
                state.connection.set(Connection::Online);
                state.call.set(Some(fixture(ch)));
                state.groups_ready.write().insert(other);
                for id in [ch, other] {
                    state.messages.write().insert(id, (0..32).map(|i| test_line(user, i)).collect());
                }
                handle.set(Some(state));
            });
            if shell {
                return rsx! {div {class:"root theme-dark",super::super::shell::Shell{}}};
            }
            let current = state.channel.read().unwrap();
            rsx! {div { class:"root theme-dark", div {class:"main",
                if state.dm(current).is_some() {
                    super::super::chat_view::ChatView { channel: current }
                } else {
                    VoiceArea { channel: current }
                }
            }}}
        }
        super::super::register_fonts();
        let handle = Rc::new(Cell::new(None));
        let ch = ChannelId::new();
        let mut doc = TestDoc::new(VirtualDom::new_with_props(panel, (ch, handle.clone(), shell)), Default::default());
        let mut vp = doc.inner.get_viewport();
        vp.window_size = (900, 560);
        doc.inner.set_viewport(vp);
        doc.inner.add_user_agent_stylesheet(super::super::STYLE);
        doc.inner.add_user_agent_stylesheet(":root { font-size: 20px; }");
        doc.initial_build();
        refresh(&mut doc);
        (doc, handle.get().unwrap(), ch)
    }
    fn test_line(author: super::super::UserId, i: i64) -> crate::messages::ChatMessage {
        crate::messages::ChatMessage {
            id: super::super::MessageId::new(),
            author,
            created_at: 1700000000000 + i * 1000,
            content: Some(sivryn_client_core::protocol::model::MessageContent {
                body: format!("Строка {i}: готовимся к вечерней игре вместе"),
                ..Default::default()
            }),
            edited: false,
            reactions: vec![],
        }
    }
    fn refresh(doc: &mut TestDoc) {
        use blitz_dom::Document;
        for _ in 0..6 {
            if !doc.poll(None) {
                break;
            }
        }
        doc.inner.resolve(0.0);
    }
    fn elem(doc: &TestDoc, selector: &str) -> usize {
        doc.inner.query_selector(selector).unwrap().unwrap_or_else(|| panic!("missing {selector}"))
    }
    fn pos(doc: &TestDoc) -> f64 {
        doc.inner.get_node(elem(doc, ".messages")).unwrap().scroll_offset.y
    }
    fn wheel(doc: &mut TestDoc, y: f64) {
        let pane = elem(doc, ".messages");
        doc.inner.scroll_node_by(pane, 0., y);
        refresh(doc);
    }
    #[test]
    fn voice22_protection_requires_ticket_and_live_manager() {
        use VoiceProtection::*;
        assert_eq!(voice_protection(true, Some(true), false), E2ee);
        assert_eq!(voice_protection(false, Some(false), false), TransportOnly);
        assert_eq!(voice_protection(true, Some(false), false), Unconfirmed);
        assert_eq!(voice_protection(false, Some(true), false), Unconfirmed);
        for ticket in [true, false] {
            assert_eq!(voice_protection(ticket, None, false), Unconfirmed);
            for enabled in [Some(true), Some(false), None] {
                assert_eq!(voice_protection(ticket, enabled, true), Reconnecting);
            }
        }
    }

    #[test]
    fn voice22_badge_shield_only_for_e2ee() {
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        fn panel(enabled: bool) -> Element {
            let status = voice_protection(enabled, Some(enabled), false);
            rsx! { div { class: "root theme-dark", div { class: "call compact", VoiceProtectionBadge { status } } } }
        }
        super::super::register_fonts();
        for (enabled, key) in [(false, "call.transport_only"), (true, "call.e2ee")] {
            let mut doc = TestDoc::new(VirtualDom::new_with_props(panel, enabled), Default::default());
            let mut vp = doc.inner.get_viewport();
            vp.window_size = (900, 560);
            doc.inner.set_viewport(vp);
            doc.inner.add_user_agent_stylesheet(super::super::STYLE);
            doc.initial_build();
            doc.inner.resolve(0.0);
            let badge = doc.inner.get_node(elem(&doc, ".voice-protection")).unwrap();
            assert_ne!(t(key), key);
            assert_eq!(badge.text_content().trim(), format!("{}: {}", t("net.voice"), t(key)));
            assert_eq!(doc.inner.query_selector(".voice-protection.e2ee-badge").unwrap().is_some(), enabled);
            assert_eq!(doc.inner.query_selector(".voice-protection svg").unwrap().is_some(), enabled);
            assert!(badge.final_layout.size.width <= 500. && badge.final_layout.size.height >= 14.);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pinned24_call_switch_and_return() {
        let (mut d, mut state, ch) = room_fixture(true);
        let assert_pinned = |d: &TestDoc| {
            for sel in [".rail", ".sidebar-wrap"] {
                assert!(d.inner.query_selector(sel).unwrap().is_some(), "{sel} missing during call");
                assert!(d.inner.get_node(elem(d, sel)).unwrap().final_layout.size.width >= 48.);
            }
        };
        assert_pinned(&d);
        for sel in [".call .my-profile", ".call .night-leave", ".call .voice-protection"] {
            let n = d.inner.get_node(elem(&d, sel)).unwrap();
            let p = n.absolute_position(0., 0.);
            let right = p.x + n.final_layout.size.width;
            let parent = d.inner.get_node(elem(&d, ".call")).unwrap();
            let start = parent.absolute_position(0., 0.).x;
            assert!(
                p.x >= start - 1.
                    && right <= start + parent.final_layout.size.width + 1.
                    && p.y + n.final_layout.size.height <= 561.,
                "{sel} {p:?} {right} {start} {:?}",
                parent.final_layout.size
            );
        }
        let other = state.guilds.peek()[0].channels[1].id;
        for id in [other, ch] {
            state.channel.set(Some(id));
            refresh(&mut d);
            assert_pinned(&d);
        }
        state.call.set(None);
        refresh(&mut d);
        assert_pinned(&d);
    }
    #[tokio::test(flavor = "current_thread")]
    async fn voice22_night_room_and_compact_dm_at_900() {
        let (mut doc, mut state, _) = scroll_room();
        let check = |doc: &TestDoc, selector: &str, expected: &str| {
            let badge = doc.inner.get_node(elem(doc, selector)).unwrap();
            // No RTC room in this fixture: even an E2EE ticket is not proof.
            assert_eq!(badge.text_content().trim(), format!("{}: {expected}", t("net.voice")));
            assert!(doc.inner.query_selector(".call .e2ee-badge").unwrap().is_none());
            let p = badge.absolute_position(0., 0.);
            let size = badge.final_layout.size;
            let call = doc.inner.get_node(elem(doc, ".call")).unwrap();
            let left = call.absolute_position(0., 0.).x;
            let stage = doc.inner.get_node(elem(doc, ".stage")).unwrap();
            assert!(size.width > 50. && size.height >= 14. && p.x >= left && p.y >= 0.);
            assert!(p.x + size.width <= (left + call.final_layout.size.width).min(900.) + 1.);
            assert!(p.y + size.height <= stage.absolute_position(0., 0.).y + 1.);
            assert!(stage.final_layout.size.height >= 180.);
        };
        check(&doc, ".voice-area .call .voice-protection", t("call.protection_unknown"));
        let dm = ChannelId::new();
        state.dms.set(vec![
            serde_json::from_value(serde_json::json!({
                "channel":{"id":dm,"kind":"dm","name":"Ночная линия","position":0,"e2ee":true},
                "members":[]
            }))
            .unwrap(),
        ]);
        state.channel.set(Some(dm));
        let mut private = fixture(dm);
        private.join.e2ee = false;
        state.call.set(Some(private));
        let selector = ".night-live .dm-call .call.compact .voice-protection";
        refresh(&mut doc);
        check(&doc, selector, t("call.protection_unknown"));
        state.settings.write().mixer_collapsed = true;
        state.voice_reconnecting.set(true);
        refresh(&mut doc);
        check(&doc, selector, t("net.rejoin"));
        state.voice_reconnecting.set(false);
        state.call.write().as_mut().unwrap().participants.truncate(1);
        refresh(&mut doc);
        assert!(doc.inner.query_selector(".night-mixer").unwrap().is_none());
        check(&doc, selector, t("call.protection_unknown"));
        state.call.set(None);
        refresh(&mut doc);
        assert!(doc.inner.query_selector(".voice-protection").unwrap().is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn network18d_voice_separate_from_gateway_and_local_mic() {
        let (_doc, state, _) = scroll_room();
        let status = || super::super::network::voice_status(state, false, false).1;
        // The shared room fixture starts with a remote participant speaking.
        assert_eq!(status(), "net.hearing");
        let me = state.call.peek().as_ref().unwrap().identity.clone();
        let mut writer = state;
        writer.call.write().as_mut().unwrap().speakers = vec![me];
        assert_eq!(status(), "net.incall");
        writer.connection.set(super::super::Connection::Offline);
        writer.call.write().as_mut().unwrap().speakers.push("other-voice".into());
        assert_eq!(status(), "net.hearing");
        writer.voice_reconnecting.set(true);
        assert_eq!(status(), "net.rejoin");
        writer.call.set(None);
        assert_eq!(status(), "net.idle");
        assert_eq!(super::super::network::voice_status(state, false, true).1, "net.stock");
        assert_eq!(super::super::network::voice_status(state, true, false).1, "net.blocked");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn scroll15_reading_survives_hidden_side_chat() {
        let (mut doc, mut state, ch) = scroll_room();
        let end = pos(&doc);
        assert!(end > 550., "no overflow: {end}");
        wheel(&mut doc, 432.);
        let reading = pos(&doc);
        assert!((end - reading - 432.).abs() < 1.);
        let user = state.messages.peek()[&ch][0].author;
        state.messages.write().get_mut(&ch).unwrap().push(test_line(user, 32));
        refresh(&mut doc);
        assert_eq!(pos(&doc), reading, "new message jumped");
        state.voice_chat.set(false);
        refresh(&mut doc);
        assert!(doc.inner.query_selector(".messages").unwrap().is_none());
        state.messages.write().get_mut(&ch).unwrap().push(test_line(user, 33));
        state.voice_chat.set(true);
        refresh(&mut doc);
        assert_eq!(pos(&doc), reading, "reading position lost on remount");
        wheel(&mut doc, -1e6);
        let latest = pos(&doc);
        assert!(latest > end);
        state.messages.write().get_mut(&ch).unwrap().push(test_line(user, 34));
        refresh(&mut doc);
        assert!(pos(&doc) > latest, "scrolling to bottom must re-enable following");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn scroll15_restore_message_not_just_pixel_offset() {
        verify_history_reflow(false);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn scroll15_compact_history() {
        verify_history_reflow(true);
    }

    fn verify_history_reflow(compact: bool) {
        let (mut doc, mut state, ch) = scroll_room();
        state.settings.write().appearance.compact = compact;
        refresh(&mut doc);
        wheel(&mut doc, 650.);
        let top = |doc: &TestDoc| {
            doc.inner
                .get_node(elem(doc, ".messages"))
                .unwrap()
                .children
                .iter()
                .find_map(|&id| {
                    let n = doc.inner.get_node(id)?;
                    if !n
                        .attrs()?
                        .iter()
                        .find(|a| &*a.name.local == "class")?
                        .value
                        .split_whitespace()
                        .any(|c| c == "msg" || c == "msg-wrap")
                    {
                        return None;
                    }
                    let y = n.final_layout.location.y as f64 - pos(doc);
                    (y + n.final_layout.size.height as f64 > 0.).then(|| (n.text_content(), y))
                })
                .unwrap()
        };
        let before = top(&doc);
        let author = state.messages.peek()[&ch][0].author;
        state.messages.write().get_mut(&ch).unwrap().insert(0, test_line(author, -1));
        refresh(&mut doc);
        assert_eq!(before, top(&doc), "older history displaced the visible message");
        state.settings.write().voice_chat_width = 365.;
        refresh(&mut doc);
        let after = top(&doc);
        assert_eq!(before.0, after.0, "reflow displaced the visible message");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn scroll15_draft_through_fullscreen_and_side_chat() {
        use super::super::fullscreen::{FullView, open};
        let (mut doc, mut state, ch) = scroll_room();
        let reply = state.messages.peek()[&ch][5].id;
        let text = "Привет! 👋\nВторая строка";
        let file = crate::files::prepare("карта.txt".into(), b"map".to_vec());
        {
            let mut all = state.composer.write();
            let c = all.entry(ch).or_default();
            c.draft = text.into();
            c.reply_to = Some(reply);
            c.files.push(file.clone());
        }
        refresh(&mut doc);
        let value = |doc: &TestDoc| {
            doc.inner
                .get_node(elem(doc, "textarea"))
                .unwrap()
                .element_data()
                .unwrap()
                .text_input_data()
                .unwrap()
                .editor
                .raw_text()
                .to_string()
        };
        assert_eq!(value(&doc), text);
        open(state, FullView::Feed("headless".into()));
        assert!(state.full_view.peek().is_some());
        assert_eq!(state.visible(), None);
        state.voice_chat.set(false);
        refresh(&mut doc);
        assert!(doc.inner.query_selector("textarea").unwrap().is_none());
        super::super::close_topmost(state);
        assert!(state.full_view.peek().is_none());
        state.voice_chat.set(true);
        refresh(&mut doc);
        assert_eq!(value(&doc), text, "remounted native editor lost unsent text");
        let map = state.composer.peek();
        let c = &map[&ch];
        assert_eq!(c.reply_to, Some(reply));
        assert!(c.files == vec![file]);
        assert!(doc.inner.query_selector(".pending-file").unwrap().is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn scroll15_channel_and_session_isolation() {
        let (mut doc, mut state, a) = scroll_room();
        let b = state.guilds.peek()[0].channels[1].id;
        let end = pos(&doc);
        wheel(&mut doc, 570.);
        let first = pos(&doc);
        let mut switch = |ch, doc: &mut TestDoc| {
            state.open_channel(ch);
            state.call.set(Some(fixture(ch)));
            state.voice_chat.set(true);
            refresh(doc);
        };
        switch(b, &mut doc);
        assert_eq!(pos(&doc), end, "second channel inherited first offset");
        wheel(&mut doc, 245.);
        let second = pos(&doc);
        assert!(second > first && second < end);
        switch(a, &mut doc);
        assert_eq!(pos(&doc), first);
        switch(b, &mut doc);
        assert_eq!(pos(&doc), second);
        *state.scroll_session.write() += 1;
        refresh(&mut doc);
        assert_eq!(pos(&doc), end, "new login inherited prior session's history offset");
    }

    fn paste_key(doc: &mut TestDoc, label: &str, repeat: bool) {
        use blitz_dom::{
            Document,
            input_editing::input_events::{BlitzKeyEvent, KeyState, UiEvent},
        };
        let node = elem(doc, "textarea");
        doc.inner.set_focus_to(node);
        doc.handle_ui_event(UiEvent::KeyDown(BlitzKeyEvent {
            key: Key::Character(label.into()),
            code: Code::KeyV,
            modifiers: Modifiers::CONTROL,
            location: Location::Standard,
            is_auto_repeating: repeat,
            is_composing: false,
            state: KeyState::Pressed,
            text: None,
        }));
        refresh(doc);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn paste16_real_text_input_uses_physical_key() {
        use blitz_dom::input_editing::input_shell::{ClipboardError, ShellProvider};
        struct Text;
        impl ShellProvider for Text {
            fn get_clipboard_text(&self) -> Result<String, ClipboardError> {
                Ok("Текст ✨".into())
            }
        }
        let (mut doc, state, ch) = scroll_room();
        doc.inner.set_shell_provider(std::sync::Arc::new(Text));
        paste_key(&mut doc, "v", false);
        assert_eq!(state.composer.peek()[&ch].draft, "Текст ✨");
        paste_key(&mut doc, "м", false);
        let all = state.composer.peek();
        let c = &all[&ch];
        assert_eq!(c.draft, "Текст ✨Текст ✨");
        assert!(c.files.is_empty() && !c.sending);
    }

    fn put_test_image() {
        super::super::paste::TEST_IMAGE.with(|clip| {
            *clip.borrow_mut() = Some(arboard::ImageData {
                width: 2,
                height: 1,
                bytes: std::borrow::Cow::Owned(vec![12, 34, 56, 255, 90, 80, 70, 128]),
            })
        });
    }
    #[tokio::test(flavor = "current_thread")]
    async fn paste16_png_stays_in_draft() {
        use super::super::Permissions;
        let (mut doc, mut state, ch) = scroll_room();
        state.guilds.write()[0].permissions =
            Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::ATTACH_FILES;
        let reply = state.messages.peek()[&ch][1].id;
        {
            let mut all = state.composer.write();
            let c = all.entry(ch).or_default();
            c.draft = "Посмотри 👀".into();
            c.reply_to = Some(reply);
        }
        refresh(&mut doc);
        put_test_image();
        paste_key(&mut doc, "м", false);
        paste_key(&mut doc, "м", true);
        for _ in 0..30 {
            tokio::time::sleep(std::time::Duration::from_millis(8)).await;
            refresh(&mut doc);
            if !state.composer.peek()[&ch].files.is_empty() {
                break;
            }
        }
        let all = state.composer.peek();
        let c = &all[&ch];
        assert_eq!(c.files.len(), 1, "one screenshot, not zero or repeated");
        let f = &c.files[0];
        assert_eq!(f.mime, "image/png");
        assert!(f.name.ends_with(".png"));
        assert_eq!((f.width, f.height), (Some(2), Some(1)));
        assert!(f.thumbnail.is_some());
        assert_eq!(
            image::load_from_memory(f.bytes.as_slice()).unwrap().to_rgba8().as_raw(),
            &vec![12, 34, 56, 255, 90, 80, 70, 128]
        );
        assert_eq!(c.draft, "Посмотри 👀");
        assert_eq!(c.reply_to, Some(reply));
        assert!(!c.sending);
        assert!(doc.inner.query_selector(".pending-file .pending-remove").unwrap().is_some());
        let preview = doc.inner.get_node(elem(&doc, ".pending-thumbnail")).unwrap().final_layout;
        assert!(preview.size.width >= 48. && preview.size.height >= 30.);
        assert!(doc.inner.get_node(elem(&doc, "textarea")).unwrap().final_layout.size.width > 60.);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn paste16_respects_permissions_and_editing() {
        use super::super::Permissions;
        let (mut doc, mut state, ch) = scroll_room();
        state.guilds.write()[0].permissions = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES;
        state.composer.write().entry(ch).or_default().draft = "Оставить".into();
        refresh(&mut doc);
        put_test_image();
        paste_key(&mut doc, "v", false);
        assert!(state.toasts.peek().iter().any(|t| t.error && t.text == crate::i18n::t("chat.paste_denied")));
        state.guilds.write()[0].permissions |= Permissions::ATTACH_FILES;
        let target = state.messages.peek()[&ch][2].id;
        state.composer.write().get_mut(&ch).unwrap().editing = Some(target);
        paste_key(&mut doc, "м", false);
        assert!(state.toasts.peek().iter().any(|t| t.error && t.text == crate::i18n::t("chat.paste_edit")));
        let all = state.composer.peek();
        let c = &all[&ch];
        assert!(!c.pasting && c.files.is_empty() && c.draft == "Оставить" && c.editing == Some(target));
    }

    fn viewer_doc() -> (TestDoc, AppState) {
        use super::super::{ViewerImage, media};
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        use std::cell::Cell;
        fn panel(handle: Rc<Cell<Option<AppState>>>) -> Element {
            let mut state = super::super::use_initial_state(crate::settings::Settings::default);
            use_context_provider(|| state);
            use_hook(move || {
                let name = "Очень длинное имя скриншота с кириллицей и эмодзи 🏡 ".repeat(4) + ".png";
                let attachment=serde_json::from_value(serde_json::json!({"file_id":sivryn_client_core::protocol::FileId::new(),"name":name,"size":64,"key":"","mime":"image/png"})).unwrap();
                state.viewer.set(Some(ViewerImage {
                    width: 1920,
                    height: 1080,
                    zoom: Some(1.0),
                    name,
                    url: None,
                    attachment: Some(attachment),
                    frames: tokio::sync::watch::channel(None).1,
                }));
                handle.set(Some(state));
            });
            rsx! {div { class:"root theme-dark", if state.viewer.read().is_some(){ media::ImageViewer{} } }}
        }
        super::super::register_fonts();
        let handle = Rc::new(Cell::new(None));
        let mut doc = TestDoc::new(VirtualDom::new_with_props(panel, handle.clone()), Default::default());
        let mut vp = doc.inner.get_viewport();
        vp.window_size = (900, 560);
        doc.inner.set_viewport(vp);
        doc.inner.add_user_agent_stylesheet(super::super::STYLE);
        doc.inner.add_user_agent_stylesheet(":root { font-size: 20px; }");
        doc.initial_build();
        refresh(&mut doc);
        (doc, handle.get().unwrap())
    }
    fn viewer_gesture(doc: &mut TestDoc, from: (f32, f32), to: (f32, f32)) {
        use blitz_dom::{
            Document,
            input_editing::input_events::{BlitzMouseButtonEvent, MouseEventButton, MouseEventButtons, UiEvent},
        };
        let event = |(x, y), held| BlitzMouseButtonEvent {
            x,
            y,
            button: MouseEventButton::Main,
            buttons: if held { MouseEventButtons::Primary } else { MouseEventButtons::empty() },
            mods: Modifiers::empty(),
        };
        for ev in [
            UiEvent::MouseMove(event(from, false)),
            UiEvent::MouseDown(event(from, true)),
            UiEvent::MouseMove(event(to, true)),
            UiEvent::MouseUp(event(to, false)),
        ] {
            doc.handle_ui_event(ev);
            refresh(doc);
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn viewer17_drag_moves_image_without_click() {
        let (mut doc, state) = viewer_doc();
        let offset = |doc: &TestDoc| doc.inner.get_node(elem(doc, ".viewer-stage")).unwrap().scroll_offset;
        let start = offset(&doc);
        viewer_gesture(&mut doc, (420., 230.), (327., 182.));
        let end = offset(&doc);
        assert_eq!((end.x - start.x, end.y - start.y), (93., 48.), "drag must pan the photo");
        assert_eq!(state.viewer.peek().as_ref().unwrap().zoom, Some(1.0));
        viewer_gesture(&mut doc, (327., 182.), (751., 320.));
        assert_eq!((offset(&doc).x, offset(&doc).y), (0., 0.));
        viewer_gesture(&mut doc, (379., 260.), (379., 260.));
        assert!(state.viewer.peek().as_ref().unwrap().zoom.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn viewer17_toolbar_with_long_name() {
        let (mut doc, state) = viewer_doc();
        let rect = |doc: &TestDoc, sel: &str| {
            let n = doc.inner.get_node(elem(doc, sel)).unwrap();
            let pos = n.absolute_position(0., 0.);
            let size = n.final_layout.size;
            (pos.x, pos.y, size.width, size.height)
        };
        let mut edge = 0.;
        for sel in [".viewer-minus", ".viewer-fit", ".viewer-plus", ".viewer-copy", ".viewer-save", ".viewer-close"] {
            let (x, y, w, h) = rect(&doc, sel);
            assert!(x >= edge && w >= 30. && h >= 30. && x + w <= 900. && y + h <= 560., "{sel} {x} {y} {w} {h}");
            edge = x + w;
        }
        let click = |doc: &mut TestDoc, sel: &str| {
            let (x, y, w, h) = rect(doc, sel);
            let p = (x + w / 2., y + h / 2.);
            viewer_gesture(doc, p, p);
        };
        use super::super::menu::{MenuAction, VIEWER_ACTION};
        let expected = state.viewer.peek().as_ref().unwrap().attachment.clone().unwrap();
        click(&mut doc, ".viewer-copy");
        assert_eq!(VIEWER_ACTION.with(|s| s.take()), Some(MenuAction::CopyImage(expected.clone())));
        click(&mut doc, ".viewer-save");
        assert_eq!(VIEWER_ACTION.with(|s| s.take()), Some(MenuAction::SaveFile(expected)));
        click(&mut doc, ".viewer-plus");
        assert_eq!(state.viewer.peek().as_ref().unwrap().zoom, Some(1.25));
        click(&mut doc, ".viewer-minus");
        assert_eq!(state.viewer.peek().as_ref().unwrap().zoom, Some(1.));
        click(&mut doc, ".viewer-fit");
        assert!(state.viewer.peek().as_ref().unwrap().zoom.is_none());
        click(&mut doc, ".viewer-close");
        assert!(state.viewer.peek().is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn viewer17_plain_wheel_never_zooms_call_behind_viewer() {
        use super::super::media;
        let (mut doc, state) = viewer_doc();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (call_tx, mut call_rx) = tokio::sync::mpsc::unbounded_channel();
        set_zoom_target(1717, Some(&call_tx));
        assert!(media::plain_wheel(&tx, 1.));
        assert!(call_rx.try_recv().is_err(), "wheel leaked through viewer to screen share");
        media::wheel_zoom(state, rx.try_recv().unwrap());
        refresh(&mut doc);
        assert_eq!(state.viewer.peek().as_ref().unwrap().zoom, Some(1.25));
        media::wheel_zoom(state, 120.);
        refresh(&mut doc);
        assert_eq!(state.viewer.peek().as_ref().unwrap().zoom, Some(4.));
        media::wheel_zoom(state, -120.);
        refresh(&mut doc);
        assert!(state.viewer.peek().as_ref().unwrap().zoom.is_none());
        super::super::close_topmost(state);
        refresh(&mut doc);
        assert!(media::plain_wheel(&tx, -1.));
        set_zoom_target(1717, None);
        assert_eq!(call_rx.try_recv().unwrap(), -1.);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stale_voice_events_cannot_end_rejoined_room() {
        let room = ChannelId::new();
        let old = fixture(room);
        let ticket = Rc::downgrade(&old.call);
        assert!(owns_call(&old.clone(), room, &ticket));
        let next = fixture(room);
        assert!(!owns_call(&next, room, &ticket), "old disconnect would remove the new call");
        drop(old);
        assert!(!owns_call(&next, room, &ticket));
    }

    #[test]
    fn night_mixer_frees_stage_space_and_keeps_call_controls() {
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        fn room(folded: bool) -> Element {
            let mut state = super::super::use_initial_state(crate::settings::Settings::default);
            use_context_provider(|| state);
            use_hook(move || {
                state.settings.write().mixer_collapsed = folded;
                state.call.set(Some(fixture(ChannelId::new())));
            });
            rsx! {div { class:"root theme-dark",div {class:"chat night-room",header{class:"topbar",super::super::mixer::RoomTools{private:true}}
              div{class:"chat-flow night-live", div{class:"dm-call", CallView{compact:true}} div{class:"chat-body"}}
            }}}
        }
        super::super::register_fonts();
        for size in [(900, 560), (1280, 800)] {
            let mut heights = vec![];
            for folded in [false, true] {
                let mut doc =
                    dioxus_native::DioxusDocument::new(VirtualDom::new_with_props(room, folded), Default::default());
                let mut vp = doc.inner.get_viewport();
                vp.window_size = size;
                doc.inner.set_viewport(vp);
                doc.inner.add_user_agent_stylesheet(super::super::STYLE);
                doc.inner.add_user_agent_stylesheet(":root { font-size: 18px; }");
                doc.initial_build();
                doc.inner.resolve(0.0);
                let rect = |sel: &str| {
                    doc.inner
                        .get_node(doc.inner.query_selector(sel).unwrap().unwrap_or_else(|| panic!("missing {sel}")))
                        .unwrap()
                        .final_layout
                };
                assert!(rect(".topbar .my-profile").size.width >= 34.);
                let stage = rect(".stage").size;
                let mixer = rect(".night-mixer").size;
                let ctrl = rect(".controls").size;
                let chat = rect(".chat-body").size;
                eprintln!("{size:?} folded={folded} stage={stage:?} mixer={mixer:?} controls={ctrl:?} chat={chat:?}");
                assert!(stage.width >= 500. && stage.height >= 180. && chat.width >= 275.);
                assert!(rect(".mix-fold").size.height >= 30.);
                assert!(rect(".night-stop").size.width >= 115. && rect(".night-leave").size.width >= 35.);
                assert_eq!(doc.inner.query_selector(".mix-track").unwrap().is_none(), folded);
                if !folded {
                    assert!(rect(".mix-track .slider-hit").size.width >= 90.);
                    assert!(rect(".mix-stream").size.height >= 32.);
                }
                heights.push((stage.height, ctrl.height, chat.width));
            }
            assert!(heights[1].0 - heights[0].0 >= 96.);
            assert_eq!(heights[1].1, heights[0].1);
            assert_eq!(heights[1].2, heights[0].2);
        }
    }

    #[test]
    fn dm_share_does_not_collapse_in_a_short_stage() {
        use dioxus_native::prelude::dioxus_core::VirtualDom;
        fn stage(hidden: bool) -> Element {
            rsx! {div { class: "root theme-dark",
                div { class: "dm-call", style: "width: 550px; height: 260px;",
                div { class: "call compact",
                    div { class: "stage focus", div { class: if hidden { "stage-tiles focus strip-hidden" } else { "stage-tiles focus" },
                       div { class: "strip-toggle-row", "Показать участников" }
                       div { class: "tile screen large", canvas { class: "video" }
                        div {class: "tile-controls", div {class: "tile-fullscreen"} }
                       }
                       if !hidden { div {class: "tile participant"} div {class: "tile participant"} }
                    }}
                    div { class: "controls", div {class: "icon-button control"} }
                }}
            }}
        }
        super::super::register_fonts();
        for hidden in [true, false] {
            let mut doc =
                dioxus_native::DioxusDocument::new(VirtualDom::new_with_props(stage, hidden), Default::default());
            let mut viewport = doc.inner.get_viewport();
            viewport.window_size = (900, 560);
            doc.inner.set_viewport(viewport);
            doc.inner.add_user_agent_stylesheet(super::super::STYLE);
            doc.inner.add_user_agent_stylesheet(":root { font-size: 18px; }");
            doc.initial_build();
            doc.inner.resolve(0.0);
            let rect =
                |sel: &str| doc.inner.get_node(doc.inner.query_selector(sel).unwrap().unwrap()).unwrap().final_layout;
            let video = rect(".tile.screen .video").size;
            let button = rect(".tile-fullscreen").size;
            eprintln!("compact screen={video:?}, fullscreen={button:?}");
            assert!(video.width >= 480. && video.height >= if hidden { 135. } else { 90. });
            assert!(button.width >= 30. && button.height >= 30.);
        }
    }

    #[test]
    fn zoom_goes_in_steps_and_stays_in_the_picture() {
        assert_eq!(step_zoom(1.0, 1.0), 1.5);
        assert_eq!(step_zoom(1.5, 3.0), 2.0);
        assert_eq!(step_zoom(6.0, 1.0), 6.0);
        assert_eq!(step_zoom(2.0, -1.0), 1.5);
        assert_eq!(step_zoom(1.0, -1.0), 1.0);
        // At 2× the shown half can't move past the edges.
        let view = View { zoom: 2.0, centre: (0.95, 0.1) };
        assert_eq!(view.bounds(), ((0.5, 0.0), (1.0, 0.5)));
    }
}
