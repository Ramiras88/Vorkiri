//! Night Line: UI-only folding. The call and its existing audio keys own the mix.
use super::{
    AppState, SettingsPage,
    icons::{Icon, Svg},
    widgets::{Avatar, IconButton, Slider},
};
use crate::i18n::t;
use crate::settings::Settings;
use dioxus_native::prelude::*;
use sivryn_media::{TrackSource, screen_volume_key};

fn fold(state: AppState) {
    state.update_settings(|s| s.mixer_collapsed = !s.mixer_collapsed);
}

#[component]
pub(super) fn RoomTools(private: bool) -> Element {
    let mut state = use_context::<AppState>();
    let opened = !state.settings.read().mixer_collapsed;
    let visible =
        if private { state.call.read().as_ref().is_some_and(|c| !c.dm_chat_hidden) } else { *state.voice_chat.read() };
    rsx! {
        button{class:if opened{"night-btn selected"}else{"night-btn"},aria_expanded:"{opened}",title:if opened{t("mix.hide")}else{t("mix.show")},onclick:move |_|fold(state),
            Svg{icon:Icon::Volume,size:16} {t("mix.title")}}
        button{class:if visible{"night-btn selected"}else{"night-btn"},aria_expanded:"{visible}",title:if visible{t("channels.close_chat")}else{t("channels.open_chat")},onclick:move |_|{
            if private {
                if let Some(c)=state.call.write().as_mut(){c.dm_chat_hidden=visible;}
            } else {state.voice_chat.toggle();}
        },Svg{icon:Icon::Message,size:16} {t("mix.chat")}}
        super::settings_view::ProfileButton{}
        IconButton{icon:Icon::Settings,size:18,title:t("settings.voice"),onclick:move |_|state.settings_page.set(Some(SettingsPage::Voice))}
    }
}

#[derive(Clone, PartialEq)]
struct Source {
    id: String,
    name: String,
    stream: bool,
    speaking: bool,
    silent: bool,
}
impl Source {
    fn volume_key(&self) -> String {
        if self.stream { screen_volume_key(&self.id) } else { self.id.clone() }
    }
}

fn toggle_sources(settings: &mut Settings, keys: &[String]) {
    let restore = keys.iter().all(|k| settings.muted_users.contains(k));
    for key in keys {
        if restore {
            settings.muted_users.remove(key);
        } else {
            settings.muted_users.insert(key.clone());
        }
    }
}

#[component]
pub(super) fn Mixer() -> Element {
    let state = use_context::<AppState>();
    let closed = state.settings.read().mixer_collapsed;
    let call = state.call.read();
    let Some(c) = call.as_ref() else { return rsx! {} };
    let mut sources = vec![];
    let mut streams = vec![];
    for p in c.participants.iter().filter(|p| p.identity != c.identity) {
        let name = p
            .identity
            .parse()
            .ok()
            .map(|id| state.display_name_in(state.guild_of(c.channel), id))
            .unwrap_or_else(|| p.name.clone());
        sources.push(Source {
            id: p.identity.clone(),
            name: name.clone(),
            stream: false,
            speaking: c.speakers.contains(&p.identity),
            silent: p.muted || p.deafened,
        });
        if p.sharing || c.feeds.iter().any(|f| f.source == TrackSource::Screenshare && f.participant == p.identity) {
            streams.push(Source { id: p.identity.clone(), name, stream: true, speaking: false, silent: false });
        }
    }
    if sources.is_empty() {
        return rsx! {};
    }
    let keys = streams.iter().map(Source::volume_key).collect::<Vec<_>>();
    let all_off = keys.iter().all(|k| state.settings.read().muted_users.contains(k));
    sources.extend(streams);
    let n = sources.len();
    let deaf = *state.deafened.read();
    rsx! {div{class:"night-mixer",
        div{class:"mix-head",
            button{class:"night-btn mix-fold",aria_expanded:"{!closed}",onclick:move |_|fold(state),
                Svg{icon:if closed{Icon::ChevronRight}else{Icon::ChevronDown},size:17}
                {t("mix.title")} span{class:"mix-hint",if closed{{t("mix.show")}}else{{t("mix.hide")}}}
            }
            if !keys.is_empty(){button{class:"night-btn mix-only",aria_pressed:"{all_off}",onclick:move |_|state.update_settings(|s|toggle_sources(s,&keys)),
                if all_off {{t("mix.restore")}}else{{t("mix.only")}}
            }}
        }
        if !closed {
            div {class:"mix-list",
                div{class:"mix-stack",
                    for (i,source) in sources.into_iter().enumerate(){
                        Track{key:"{source.volume_key()}",source,index:i,count:n,deaf}
                    }
                }
                button {class:"mix-output",title:if deaf{t("call.undeafen")}else{t("call.deafen")},onclick:move |_|state.set_deafened(!deaf),
                    Svg{icon:if deaf{Icon::HeadphonesOff}else{Icon::Headphones},size:19}
                }
            }
        }
    }}
}

#[component]
fn Track(source: Source, index: usize, count: usize, deaf: bool) -> Element {
    let state = use_context::<AppState>();
    let key = source.volume_key();
    let saved = state.settings.read();
    let value = saved.volumes.get(&key).copied().unwrap_or(1.0);
    let muted = saved.muted_users.contains(&key);
    let max = sivryn_media::audio::volume_limit(&key);
    let pct = (value * 100.).round() as u32;
    let quiet = muted || deaf || value == 0. || source.silent;
    let sub = if quiet {
        t("mix.quiet")
    } else if source.stream {
        t("call.stream_volume")
    } else if source.speaking {
        t("mix.talk")
    } else {
        t("call.user_volume")
    };
    let label =
        format!("{}: {}", if source.stream { t("call.stream_volume") } else { t("call.user_volume") }, source.name);
    let toggle = key.clone();
    let reset = key.clone();
    let via_key = key.clone();
    let kind = if source.stream {
        "mix-stream"
    } else if index % 2 == 1 {
        "mix-second"
    } else {
        "mix-first"
    };
    let color = if quiet { "mix-off" } else { "" };
    let id = source.id.parse().ok();
    let name = source.name;
    let branch = match (count, index) {
        (2, 0) => "M0 20H12L32 40H44",
        (2, 1) => "M0 20H12L32 0H44",
        (3, 0) => "M0 20H12L25 40",
        (3, 1) => "M0 20H44 M25 0L38 20L25 40",
        (3, 2) => "M0 20H12L25 0",
        _ => "M0 20H44",
    };
    let dash = if quiet { "3 4" } else { "none" };
    rsx! {div{class:"mix-track {kind} {color}",
        if source.stream {span{class:"mix-device",Svg{icon:Icon::Monitor,size:19}}}else{Avatar{name:name.clone(),id,size:28,speaking:source.speaking&&!quiet}}
        div{class:"mix-info",title:"{label}",span{class:"mix-name","{name}"}span{class:"mix-sub","{sub}"}}
        button{class:"mix-mute",aria_pressed:"{muted}",title:if muted{t("mix.enable")}else{t("menu.mute_user")},onclick:move |_|state.update_settings(|s|toggle_sources(s,std::slice::from_ref(&toggle))),
            Svg{icon:if muted{Icon::VolumeX}else{Icon::Volume},size:17}}
        div{class:"mix-gain",role:"slider",tabindex:"0",aria_label:"{label}",aria_valuenow:"{pct}",aria_valuemin:"0",aria_valuemax:"{max*100.0}",
            onkeydown:move |e|{
                let next=match e.key(){Key::ArrowRight|Key::ArrowUp=>value+0.05,Key::ArrowLeft|Key::ArrowDown=>value-0.05,Key::Enter=>1.,Key::Home=>0.,Key::End=>max,_=>return};
                e.prevent_default();e.stop_propagation();state.update_settings(|s|s.set_participant_volume(&via_key,next));
            },
            Slider{value,min:0.,max,steps:(max*20.) as u32,onchange:move |v|state.update_settings(|s|s.set_participant_volume(&key,v))}
            div{class:"mix-unity",style:"left: {100.0 / max}%;"}
        }
        button{class:"mix-reset",title:t("call.reset_volume"),onclick:move |_|state.update_settings(|s|s.set_participant_volume(&reset,1.)),"{pct}%"}
        svg{width:"44",height:"40",view_box:"0 0 44 40",style:"width:44px;height:40px;flex-shrink:0;",fill:"none",stroke:"currentColor",stroke_width:"2.5",stroke_dasharray:"{dash}",path{d:branch}}
    }}
}
