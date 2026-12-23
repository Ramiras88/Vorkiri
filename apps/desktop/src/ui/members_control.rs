use super::{AppState, GuildId, Icon, IconButton, t};
use crate::access::Managed;
use dioxus_native::prelude::*;

type Request = (&'static str, String);

fn copy_code(code: &str) -> &'static str {
    if arboard::Clipboard::new().and_then(|mut clip| clip.set_text(code.to_owned())).is_ok() {
        t("toast.copied")
    } else {
        t("daily.copy_fail")
    }
}

#[component]
pub(super) fn MembersControl(guild: GuildId) -> Element {
    let mut state = use_context::<AppState>();
    let mut items = use_signal(Vec::<Managed>::new);
    // Never pass the invite to a rendered node, props, a toast or persistent state.
    let mut secret = use_signal(|| None::<String>);
    let mut created = use_signal(Vec::<String>::new);
    let mut notice = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let shared = state.guild(guild).map(|g| g.share_history);
    let online = *state.connection.read() == super::Connection::Online;
    let send = use_callback(move |(action, id): Request| {
        if *busy.peek() || *state.guild.peek() != Some(guild) {
            return;
        }
        let Some(s) = state.session.peek().clone() else {
            return;
        };
        if !state
            .guilds
            .peek()
            .iter()
            .any(|g| g.guild.id == guild && super::is_host_owner(&s.user.username, s.user.id, g.guild.owner_id))
        {
            return;
        }
        busy.set(true);
        notice.set(String::new());
        spawn(async move {
            if action == "create" {
                let result = match shared {
                    Some(expected) => super::check_invite(state, &s, guild, true, expected).await,
                    None => Err(t("history.unavailable").into()),
                };
                if let Err(message) = result {
                    busy.set(false);
                    notice.set(message);
                    return;
                }
            }
            match crate::access::manage(&s, guild, action, &id).await {
                Ok(panel) => {
                    if action == "create" {
                        notice.set(panel.code.as_deref().map(copy_code).unwrap_or_else(|| t("m11.fail")).into());
                        // The response has no explicit code ID. Track newly pending labels
                        // so cancelling an older invite does not remove the copy button.
                        let previous = items.peek();
                        created.set(
                            panel
                                .items
                                .iter()
                                .filter(|i| i.pending && !previous.iter().any(|old| old.id == i.id))
                                .map(|i| i.id.clone())
                                .collect(),
                        );
                        secret.set(panel.code);
                    } else {
                        created.write().retain(|id| panel.items.iter().any(|i| i.pending && &i.id == id));
                        if created.peek().is_empty() {
                            secret.set(None);
                        }
                    }
                    items.set(panel.items);
                }
                Err(err) => notice.set(err),
            }
            busy.set(false);
        });
    });
    // Initial read after mounting. Mutations are only dispatched by button clicks.
    use_effect(move || send.call(("list", String::new())));
    let loading = *busy.read();
    rsx! {
        div {class:"overlay",onclick:move |_|state.modal.set(None),
            div {class:"dialog",style:"max-width:96%;overflow-y:auto;",onclick:move |e|e.stop_propagation(),
                div {class:"dialog-header",
                    h2 {{t("m11.title")}}
                    IconButton { icon:Icon::X,size:18,onclick:move |_|state.modal.set(None) }
                }
                p {class:"muted",{t("m11.scope")}}
                p {{t("m11.hint")}}
                if let Some(shared)=shared {
                    super::InviteIssue{key:"{guild}-{shared}-{online}",guild,shared,owner:true,busy:loading,online,issue:move |_|send.call(("create",String::new()))}
                }
                if secret.read().is_some() {
                    button {class:"button",style:"flex-shrink:0;",disabled:loading,
                        onclick:move |_|if let Some(code)=secret.peek().as_deref(){notice.set(copy_code(code).into());},
                        {t("m11.copy")}}
                }
                if !notice.read().is_empty() {p {role:"status","{notice}"}}
                button {class:"button",style:"flex-shrink:0;",disabled:loading,
                    onclick:move |_|send.call(("list",String::new())),
                    {if loading {t("common.wait")} else {t("m11.refresh")}}}
                Accounts {items:items.cloned(),busy:loading,send}
            }
        }
    }
}

#[component]
fn Accounts(items: Vec<Managed>, busy: bool, send: EventHandler<Request>) -> Element {
    let mut confirm = use_signal(|| None::<String>);
    rsx! {
        for pending in [true,false] {
            h3 {{if pending {t("m11.pending")} else {t("m11.active")}}}
            if !busy && !items.iter().any(|item|item.pending==pending) { p {class:"muted",{t("m11.empty")}} }
            for item in items.iter().filter(|item|item.pending==pending) {
                {
                    let id=item.id.clone();
                    rsx! {
                        div {key:"{id}",class:"share-options",style:"flex-shrink:0;min-width:0;overflow-wrap:anywhere;",
                            if !pending {strong {class:"m11-name","{item.name}"}}
                            span {class:"muted","{id}"}
                            if pending {
                                button {class:"button m11-cancel",disabled:busy,
                                    onclick:move |_|send.call(("cancel",id.clone())),{t("m11.cancel")}}
                            } else if confirm.read().as_ref()==Some(&id) {
                                p {{t("m11.confirm")}}
                                button {class:"button danger m11-confirm",disabled:busy,
                                    onclick:move |_|{if !busy {confirm.set(None);send.call(("revoke",id.clone()));}}, {t("m11.revoke")}}
                                button {class:"button",onclick:move |_|confirm.set(None),{t("common.cancel")}}
                            } else {
                                button {class:"button m11-revoke",disabled:busy,
                                    onclick:move |_|confirm.set(Some(id.clone())),{t("m11.revoke")}}
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dioxus_native::prelude::dioxus_core::VirtualDom;

    fn preview() -> Element {
        let items = (0..20)
            .map(|n| Managed {
                id: format!("{n:016}"),
                pending: n % 2 == 0,
                name: if n % 2 == 0 { String::new() } else { "Я".repeat(32) },
            })
            .collect::<Vec<_>>();
        rsx! {div { class:"root theme-dark",
            div {class:"overlay",div {class:"dialog",style:"max-width:96%;overflow-y:auto;",
                Accounts { items, busy:false, send:move |_|{} }
            }}
        }}
    }

    #[test]
    fn members11_narrow_lists() {
        crate::ui::register_fonts();
        let mut doc = dioxus_native::DioxusDocument::new(VirtualDom::new(preview), Default::default());
        let mut vp = doc.inner.get_viewport();
        vp.window_size = (360, 480);
        doc.inner.set_viewport(vp);
        doc.inner.add_user_agent_stylesheet(crate::ui::STYLE);
        doc.initial_build();
        doc.inner.resolve(0.0);
        for selector in [".dialog", ".m11-cancel", ".m11-revoke", ".m11-name"] {
            let id = doc.inner.query_selector(selector).unwrap().unwrap();
            let size = doc.inner.get_node(id).unwrap().final_layout.size;
            assert!(size.width > 0. && size.width <= 360. && size.height > 0., "{selector}: {size:?}");
        }
        assert!(doc.inner.query_selector(".m11-confirm").unwrap().is_none());
    }
}
