use super::AppState;
use super::icons::{Icon, Logo, Svg};
use crate::i18n::t;
use dioxus_native::prelude::*;

fn is_guest(code: &str) -> bool {
    code.trim().starts_with("VK2.")
}

fn valid_nickname(nick: &str) -> bool {
    (1..=32).contains(&nick.trim().chars().count())
}

#[component]
pub fn Login() -> Element {
    let mut state = use_context::<AppState>();
    let mut code = use_signal(String::new);
    let mut nickname = use_signal(String::new);
    let saved = use_hook(crate::access::saved_guest);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut submit = move |resume: Option<String>| {
        if *busy.peek() {
            return;
        }
        let input = code.cloned();
        if resume.is_none() && input.trim().is_empty() {
            error.set(Some(t("pilot.empty").into()));
            return;
        }
        let nick = nickname.read().trim().to_owned();
        if resume.is_none() && is_guest(&input) && !valid_nickname(&nick) {
            error.set(Some(t("m11.nickname").into()));
            return;
        }
        busy.set(true);
        error.set(None);
        spawn(async move {
            let result = if let Some(role) = resume {
                crate::access::resume_guest(&role).await
            } else if is_guest(&input) {
                crate::access::enroll(&input, &nick).await
            } else {
                crate::access::activate(&input).await
            };
            match result {
                Ok(session) => {
                    code.set(String::new());
                    nickname.set(String::new());
                    state.signed_in(session);
                }
                Err(e) => {
                    busy.set(false);
                    error.set(Some(e));
                }
            }
        });
    };
    rsx! {
        div{class:"login",
            div{class:"login-card",style:"max-width:96%;max-height:88%;overflow-y:auto;",
                div{class:"login-brand", Logo{size:44} span{class:"wordmark","Vorkiri"}}
                div { class:"net-row", style:"flex-wrap:wrap;",
                button { class:"button net-login", disabled:(*busy.read()).then_some(true),
                    onclick: move |_| state.settings_page.set(Some(super::SettingsPage::Network)),
                    Svg {icon: Icon::Link,size:17} {t("settings.network")}
                }
                }
                if let Some(role) = saved {
                    button { class:"button block", style:"margin-bottom:14px;flex-shrink:0;", disabled:*busy.read(),
                        onclick:move |_|submit(Some(role.clone())), {t("m11.resume")}
                    }
                }
                if super::server_setup::by_invitation() {
                    h1{"Присоединиться по приглашению"}
                    p{class:"muted","Вставьте тот же код доступа. Для гостевого приглашения укажите имя."}
                }else{
                    h1{{t("pilot.title")}}
                    p{class:"muted",{t("pilot.hint")}}
                }
                div{class:"field", label{class:"field-label",{t("pilot.code")}}
                    PasswordInput{value:code,autofocus:true,on_enter:move |_|submit(None)}
                }
                if is_guest(&code.read()) {
                    div { class:"field",
                        label { class:"field-label", {t("m11.nickname")} }
                        input { class:"input", r#type:"text", value:"{nickname}", disabled:*busy.read(),
                            oninput:move |e| nickname.set(e.value()),
                            onkeydown:move |e| if e.key()==Key::Enter {submit(None)}
                        }
                    }
                    p { class:"muted", {t("m11.storage")} }
                }
                if let Some(err)=error.read().as_ref(){div{class:"form-error","{err}"}}
                button{class:"button primary block",disabled:*busy.read(),onclick:move |_|submit(None),
                    {if *busy.read() { t("shell.connecting") } else { t("login.login") }}
                }
            }
            p{class:"login-footer",{t("pilot.footer")}}
        }
    }
}

#[cfg(test)]
mod login202 {
    use super::*;
    use dioxus_native::{DioxusDocument, prelude::dioxus_core::VirtualDom};
    #[test]
    fn first_run_theme_matches_picker() {
        assert_eq!(crate::settings::Settings::default().appearance.theme, crate::settings::Theme::Dark);
    }
    fn mask(code: String) -> Element {
        let value = use_signal(|| code);
        rsx! {div { class:"root theme-dark",div{class:"login",div{class:"login-card",
            PasswordInput {value,autofocus:false,on_enter:move |_| {}}

        }}}}
    }
    #[test]
    fn long_code_is_clipped_before_eye() {
        crate::ui::register_fonts();
        for (width, height, size) in [(900, 560, 18), (1280, 800, 15)] {
            for guest in [false, true] {
                let code = if guest {
                    format!("VK2.{}.{}", "a".repeat(64), "b".repeat(1600))
                } else {
                    format!("VK1.Host.{}.{}", "a".repeat(64), "b".repeat(36))
                };
                let mut doc = DioxusDocument::new(VirtualDom::new_with_props(mask, code.clone()), Default::default());
                let mut vp = doc.inner.get_viewport();
                vp.window_size = (width, height);
                doc.inner.set_viewport(vp);
                doc.inner.add_user_agent_stylesheet(crate::ui::STYLE);
                doc.inner.add_user_agent_stylesheet(&format!(":root {{font-size:{size}px;}}"));
                doc.initial_build();
                doc.inner.resolve(0.);
                let get = |q: &str| doc.inner.get_node(doc.inner.query_selector(q).unwrap().unwrap()).unwrap();
                let input = get(".password-field input");
                let right = |n: &blitz_dom::Node| n.absolute_position(0., 0.).x + n.final_layout.size.width;
                assert_eq!(
                    input.element_data().unwrap().text_input_data().unwrap().editor.raw_text().len(),
                    code.len()
                );
                assert!(input.final_layout.size.width > 150. && right(input) <= right(get(".password-field")));
                assert_eq!(doc.inner.query_selector(".eye").unwrap().is_none(), guest);
                if !guest {
                    assert!(right(input) <= get(".eye").absolute_position(0., 0.).x + 0.5);
                }
                assert_eq!(
                    format!("{:?}", input.primary_styles().unwrap().clone_overflow_x()).to_lowercase(),
                    "hidden"
                );
            }
        }
    }
}

#[test]
fn members11_guest_login() {
    assert!(is_guest(" \nVK2.abc "));
    for input in ["VK1.abc", "vk2.abc", "VK2", "prefixVK2."] {
        assert!(!is_guest(input));
    }
    let long = format!("VK2.{}.{}", "a".repeat(64), "b".repeat(1600));
    assert!(pasted_code(format!(" \r\n{}\r\n{} ", &long[..220], &long[220..])) == long);
    assert!(!valid_nickname("  "));
    assert!(valid_nickname(" Ж "));
    assert!(valid_nickname(&"Я".repeat(32)));
    assert!(!valid_nickname(&"Я".repeat(33)));
}

fn pasted_code(input: String) -> String {
    if is_guest(&input) { input.trim().replace(['\r', '\n'], "") } else { input }
}

/// The reveal button is only available for legacy codes.
#[component]
fn PasswordInput(value: Signal<String>, autofocus: bool, on_enter: EventHandler<()>) -> Element {
    let mut value = value;
    let mut visible = use_signal(|| false);
    let guest = is_guest(&value.read());
    let shown = !guest && *visible.read();

    rsx! {
        div { class: "input password-field",
            input {
                r#type: if shown { "text" } else { "password" },
                autofocus,
                style: "min-width:0;flex:1;",
                value: "{value}",
                oninput: move |e| {
                    let input = e.value();
                    if is_guest(&input) {
                        visible.set(false);
                    }
                    value.set(pasted_code(input));
                },
                onkeydown: move |e| {
                    if e.key() == Key::Enter {
                        on_enter.call(());
                    }
                },
            }
            if !guest { div {
                class: "eye",
                title: if shown { t("pilot.hide_code") } else { t("pilot.show_code") },
                onclick: move |_| visible.toggle(),
                if shown {
                    Svg { icon: Icon::EyeOff, size: 18 }
                } else {
                    Svg { icon: Icon::Eye, size: 18 }
                }
            }}
        }
    }
}
