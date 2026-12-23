//! Night Line: current state above an independent next-launch editor.
use super::{
    AppState, Connection,
    icons::{Icon, Logo, Svg},
    widgets::{IconButton, Toggle},
};
use crate::{
    i18n::t,
    network::{Active, Check, Editor, probe},
};
use dioxus_native::prelude::*;
use sivryn_client_core::pilot::ProbeError;

#[component]
pub fn BeforeLogin() -> Element {
    let state = use_context::<AppState>();
    rsx! {div { class:"settings net-before",
        onkeydown:move |e| if e.key()==Key::Escape { super::close_topmost(state) },
        NetworkPane {}
    }}
}

#[component]
pub fn NetworkPane() -> Element {
    let mut state = use_context::<AppState>();
    let mut form = state.network;
    use_hook(move || form.write().enter());
    use_drop(move || {
        if let Ok(mut f) = form.try_write() {
            f.cancel()
        }
    });
    // Blitz retains the previous scroll offset when a long form disappears.
    // Remount the scroll container on edit/overview transitions, not on typing.
    let editing = form.read().open;
    rsx! {for mode in [editing] {
        div{key:"network-{mode}",class:"settings-body",
            div {class:"settings-content",NetworkPage{}}
            div {class:"settings-close",IconButton{icon:Icon::X,class:"outlined",onclick:move |_|state.settings_page.set(None)} span{"ESC"}}
        }
    }}
}

fn report(check: Check) -> Option<(&'static str, &'static str)> {
    let error = match check {
        Check::Idle => return None,
        Check::Running => return Some(("muted", "net.run")),
        Check::Passed => return Some(("net-ok", "net.passCheck")),
        Check::Api(true) => return Some(("net-ok", "net.apiOk")),
        Check::Api(false) => "net.apiErr",
        Check::WriteError => "net.failed",
        Check::Failed(e) => match e {
            ProbeError::Auth => "net.credentials",
            ProbeError::Invalid => "net.invalid",
            ProbeError::Unavailable => "net.unavailable",
            ProbeError::Denied => "net.denied",
            ProbeError::Timeout => "net.timeout",
        },
    };
    Some(("net-error", error))
}
fn run_probe(mut form: Signal<Editor>) {
    let Ok((ticket, candidate)) = form.write().start_probe() else { return };
    spawn(async move {
        let result = probe(candidate).await;
        form.write().finish(ticket, result);
    });
}
pub(super) fn voice_status(state: AppState, blocked: bool, limited: bool) -> (&'static str, &'static str) {
    if blocked {
        return ("net-error", "net.blocked");
    }
    if limited {
        return ("net-warn", "net.stock");
    }
    if state.connecting.read().is_some() {
        return ("net-warn", "net.connecting");
    }
    let call = state.call.read();
    let Some(c) = call.as_ref() else { return ("muted", "net.idle") };
    if *state.voice_reconnecting.read() {
        return ("net-warn", "net.rejoin");
    }
    // Only the local audio mixer, never a successful proxy or room handshake.
    if c.speakers.iter().any(|id| id != &c.identity) { ("net-ok", "net.hearing") } else { ("net-ok", "net.incall") }
}

#[component]
pub fn NetworkPage() -> Element {
    let state = use_context::<AppState>();
    let mut form = state.network;
    let f = form.read();
    let blocked = matches!(f.active, Active::Blocked);
    let strict = matches!(f.active, Active::Proxy(_));
    let limited = strict && !cfg!(feature = "ice-tcp");
    let signed = state.session.read().is_some();
    let (chat_color, chat) = if blocked {
        ("net-error", "net.blocked")
    } else if !signed {
        ("muted", "net.login")
    } else {
        match *state.connection.read() {
            Connection::Online => ("net-ok", "net.online"),
            Connection::Connecting => ("net-warn", "net.connecting"),
            Connection::Offline => ("net-error", "net.offline"),
        }
    };
    let (voice_color, voice) = voice_status(state, blocked, limited);
    let running = f.check == Check::Running;
    rsx! { div {class:"net-page",
        div{class:"section-title",{t("settings.network")}}
        div {class:"net-row",
            div {class:"net-grow",div{class:"muted small",{t("net.active")}}
                div{class:"net-current",{if blocked{t("net.blocked")}else if strict{"SOCKS5"}else{t("net.direct")}}}
            }
            if !f.open {button{class:"button net-edit",onclick:move |_|form.write().begin(),{t("net.edit")}}}
        }
        if strict {div{class:"muted",{t("net.strict")}}}
        if matches!(f.active,Active::Blocked){div{class:"net-error",{t("net.repair")}}}
        div {class:"net-row net-monitor",
            Logo{size:32}
            div{class:"net-branches",
                div{class:"net-row",span{class:"net-wire {chat_color}"} Svg{icon:Icon::Message,size:18} span{{t("net.chat")}} div{class:"net-value net-chat {chat_color}",{t(chat)}}}
                div{class:"net-row",span{class:"net-wire {voice_color}"} Svg{icon:Icon::Headphones,size:18} span{{t("net.voice")}} div{class:"net-value net-voice {voice_color}",{t(voice)}}}
            }
        }
        if f.pending(){div{class:"net-warn net-pending",{t(if f.next_is_proxy(){"net.nextProxy"}else{"net.nextDirect"})} " " {t("net.restart")}}}
        if !cfg!(feature="ice-tcp") && (limited || (f.open&&f.draft.proxy)||f.next_is_proxy()) {div{class:"net-warn",{t("net.limited")}}}
        if f.open {NetworkForm{}}
        else if !f.pending() && !blocked {
            if strict {button{class:"button primary net-test",disabled:running,onclick:move |_|run_probe(form),{t("net.check")}}}
            else if signed {button{class:"button primary net-api",disabled:running,onclick:move |_|{
                let Some(session)=state.session.cloned() else{return};
                let Some(ticket)=form.write().start_api() else{return};
                spawn(async move {
                    let ok=matches!(tokio::time::timeout(std::time::Duration::from_secs(8),session.api.me()).await,Ok(Ok(_)));
                    form.write().finish_api(ticket,ok);
                });
            },{t("net.api")}}}
        }
        if let Some((color,key))=report(f.check){div{class:"net-result {color}",{t(key)}}}
    }}
}

#[component]
fn NetworkForm() -> Element {
    let mut form = use_context::<AppState>().network;
    let f = form.read();
    let p = &f.draft;
    let strict = p.proxy;
    let on = "button primary net-choice";
    let off = "button net-choice";
    let can_save = f.can_save();
    rsx! {div{class:"net-form",
        div {class:"field-label", {t("net.after")}}
        div{class:"net-row",
            button{id:"net-direct",class:if strict{off}else{on},onclick:move |_|form.write().select(false),{t("net.direct")}}
            button{id:"net-proxy",class:if strict{on}else{off},onclick:move |_|form.write().select(true),"SOCKS5"}
        }
        if strict {
            if !matches!(f.active,Active::Proxy(_)){div{class:"muted small",{t("net.strict")}}}
            div{class:"net-row",
                div{class:"net-grow",label{class:"field-label",{t("net.ip")}}
                    input{class:"input net-ip",r#type:"text",placeholder:"127.0.0.1",value:"{p.ip}",oninput:move |e|{let mut f=form.write();f.changed();f.draft.ip=e.value();}}
                }
                div{class:"net-port-box", label{class:"field-label",{t("net.port")}}
                    input{class:"input net-port",r#type:"text",value:"{p.port}",oninput:move |e|{let mut f=form.write();f.changed();f.draft.port=e.value();}}
                }
            }
            div{class:"net-row net-auth", Toggle{on:f.auth,onchange:move |v|{let mut f=form.write();f.changed();f.auth=v;if !v{f.draft.password.clear()}}} span{{t("net.auth")}}}
            if f.auth {
                div{class:"net-row",
                    div{class:"net-grow",label{class:"field-label",{t("net.user")}}
                        input{class:"input net-user",r#type:"text",value:"{p.user}",oninput:move |e|{let mut f=form.write();f.changed();f.draft.user=e.value();}}
                    }
                    div{class:"net-grow",label{class:"field-label",{t("net.pass")}}
                        input{class:"input net-password",r#type:"password",placeholder:if f.reusable(){t("net.kept")}else{""},value:"{p.password}",oninput:move |e|{let mut f=form.write();f.changed();f.draft.password=e.value();}}
                    }
                }
            }
            if f.check==Check::Idle {div{class:"muted small",{t("net.testFirst")}}}
        }
        div{class:"net-row net-actions",
            if strict {button{class:"button primary net-test",disabled:f.check==Check::Running,onclick:move |_|run_probe(form),{t("net.check")}}}
            button{class:if can_save{"button primary net-save"}else{"button busy net-save"},disabled:!can_save,onclick:move |_|form.write().save(),{t(if strict{"net.save"}else{"net.switch"})}}
            button{class:"button ghost net-cancel",onclick:move |_|form.write().cancel(),{t("net.cancel")}}
        }
    }}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network_disk::Profile;
    use crate::ui::{self, SettingsPage};
    use blitz_dom::{
        Document,
        input_editing::input_events::{BlitzMouseButtonEvent, MouseEventButton, MouseEventButtons, UiEvent},
    };
    use dioxus_native::{DioxusDocument, prelude::dioxus_core::VirtualDom};
    use std::{cell::Cell, rc::Rc};
    fn panel((handle, login, saved): (Rc<Cell<Option<AppState>>>, bool, bool)) -> Element {
        let mut state = ui::use_initial_state(crate::settings::Settings::default);
        use_context_provider(|| state);
        use_hook(move || {
            state.settings_page.set(Some(SettingsPage::Network));
            if saved {
                let p = Profile { proxy: true, ip: "127.0.0.1".into(), port: "1080".into(), ..Default::default() };
                state.network.set(Editor::new(Ok(Some(p.clone())), Active::Proxy(p)));
            }
            handle.set(Some(state));
        });
        rsx! {div { class:"root theme-dark", if login {BeforeLogin{}}else{ui::settings_view::SettingsView{}}}}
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
    #[tokio::test(flavor = "current_thread")]
    async fn network18d_probe_click_does_not_change_live_status() {
        crate::network::fixture_server();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let proxy = tokio::spawn(async move {
            // Terminate CONNECT locally; no outbound socket or real credentials.
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut hello = [0; 3];
            socket.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello, [5, 1, 0]);
            socket.write_all(&[5, 0]).await.unwrap();
            let mut connect = [0; 10];
            socket.read_exact(&mut connect).await.unwrap();
            assert!(connect[..4] == [5, 1, 0, 1]);
            socket.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 1]).await.unwrap();
        });
        ui::register_fonts();
        let handle = Rc::new(Cell::new(None));
        let mut d =
            DioxusDocument::new(VirtualDom::new_with_props(panel, (handle.clone(), true, false)), Default::default());
        let mut vp = d.inner.get_viewport();
        vp.window_size = (1280, 960);
        d.inner.set_viewport(vp);
        d.inner.add_user_agent_stylesheet(ui::STYLE);
        d.initial_build();
        refresh(&mut d);
        let mut state = handle.get().unwrap();
        click(&mut d, "#net-proxy");
        click(&mut d, ".net-test");
        assert!(state.network.peek().check == Check::Failed(ProbeError::Invalid));
        {
            let mut f = state.network.write();
            f.changed();
            f.draft.ip = "127.0.0.1".into();
            f.draft.port = port.to_string();
        }
        refresh(&mut d);
        click(&mut d, ".net-test");
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while state.network.peek().check == Check::Running {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                refresh(&mut d);
            }
        })
        .await
        .unwrap();
        assert!(state.network.peek().can_save());
        proxy.await.unwrap();
        assert!(matches!(state.network.peek().active, Active::Direct));
        assert!(state.call.peek().is_none() && *state.connection.peek() == Connection::Offline);
        click(&mut d, "#net-direct");
        assert!(state.network.peek().check == Check::Idle);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn network18d_real_hybrid_controls() {
        ui::register_fonts();
        for (login, saved, w, h) in
            [(false, false, 900, 560), (false, true, 900, 560), (true, false, 900, 560), (true, true, 1280, 900)]
        {
            let handle = Rc::new(Cell::new(None));
            let mut d = DioxusDocument::new(
                VirtualDom::new_with_props(panel, (handle.clone(), login, saved)),
                Default::default(),
            );
            let mut vp = d.inner.get_viewport();
            vp.window_size = (w, h);
            d.inner.set_viewport(vp);
            d.inner.add_user_agent_stylesheet(ui::STYLE);
            d.inner.add_user_agent_stylesheet(":root {font-size:18px;}");
            d.initial_build();
            refresh(&mut d);
            let state = handle.get().unwrap();
            assert_eq!(d.inner.query_selector(".net-form").unwrap().is_some(), !saved);
            assert_eq!(matches!(state.network.peek().active, Active::Proxy(_)), saved);
            refresh(&mut d);
            if saved {
                click(&mut d, ".net-edit");
            } else {
                click(&mut d, "#net-proxy");
            }
            assert!(state.network.peek().draft.proxy && state.network.peek().open);
            let pane = d.inner.query_selector(".settings-body").unwrap().unwrap();
            let (x, y, _, _) = rect(&d, ".net-auth");
            if y > h as f32 - 50. {
                // Blitz accepts wheel deltas, not absolute offsets.
                d.inner.scroll_node_by(pane, 0., 180. - y as f64);
                refresh(&mut d);
            }
            assert!(x > 0.);
            let area = rect(&d, ".net-auth .toggle");
            let scroll = d.inner.get_node(pane).unwrap().scroll_offset.y;
            click(&mut d, ".net-auth .toggle");
            assert!(
                state.network.peek().auth,
                "login={login} saved={saved} before={y} toggle={area:?} scroll={scroll} pane={:?} form={:?}",
                rect(&d, ".settings-body"),
                rect(&d, ".net-form")
            );
            let (left, _, width, _) = rect(&d, ".net-page");
            for sel in [
                ".net-chat",
                ".net-voice",
                ".net-ip",
                ".net-port",
                ".net-user",
                ".net-password",
                ".net-test",
                ".net-save",
                ".net-cancel",
            ] {
                let (x, _, a, b) = rect(&d, sel);
                assert!(
                    x >= left - 1. && a > 48. && b >= 16. && x + a <= left + width + 1. && x + a <= w as f32,
                    "{sel} x={x} w={a} h={b} bounds={left}+{width}"
                );
            }
            d.inner.scroll_node_by(pane, 0., -2000.);
            refresh(&mut d);
            let (_, y, _, b) = rect(&d, ".net-cancel");
            assert!(y >= 0. && y + b <= h as f32, "unreachable cancel {y}+{b}");
            click(&mut d, ".net-cancel");
            assert!(!state.network.peek().open);
            assert!(d.inner.query_selector(".net-form").unwrap().is_none());
            let (_, top, _, height) = rect(&d, ".net-edit");
            assert!(top >= 0. && top + height <= h as f32, "edit button outside viewport: {top}+{height}");
            click(&mut d, ".net-edit");
            assert!(state.network.peek().open);
            ui::close_topmost(state);
            refresh(&mut d);
            assert!(!state.network.peek().open && state.settings_page.peek().is_some());
            ui::close_topmost(state);
            assert!(state.settings_page.peek().is_none());
        }
    }
}
