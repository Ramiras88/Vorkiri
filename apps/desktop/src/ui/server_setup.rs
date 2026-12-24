//! First launch: checking and installing require separate owner actions. Do not mount App before profile activation.
use std::rc::Rc;

use crate::{
    handoff::Receipt,
    provision::{Docker, Inspection},
};
use dioxus_native::prelude::*;

use super::icons::{Icon, Logo, Svg};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use sivryn_client_core::{
    provision::{AttemptId, Method, Provision, Target},
    server_profile,
};

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Page {
    #[default]
    Home,
    Details,
    Trust,
    Fetching,
    Compare,
    AwaitingHost,
    Checking,
    Report,
    Plan,
    Installing,
    Failed,
    Installed,
    Select,
    Review,
    Open,
}
#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Login {
    #[default]
    Password,
    RootKey,
    Sudo,
}
struct HostPreview {
    target: Target,
    ip: std::net::IpAddr,
    digest: [u8; 32],
    confirmed: bool,
}
#[derive(Default)]
struct Wizard {
    page: Page,
    invited: bool,
    use_local: bool,
    has_package: bool,
    invitation: Option<crate::handoff::PendingProfile>,
    name: String,
    host: String,
    port: String,
    user: String,
    method: Login,
    fingerprint: String,
    preview: Option<HostPreview>,
    pending: Option<Provision>,
    attempt: Option<AttemptId>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    report: Option<Inspection>,
    // Each visit to Plan gets a fresh identity, including Back → Plan on the same host.
    ticket: Rc<()>,
    confirm_install: bool,
    docker_consent: bool,
    root_reminder: bool,
    show_password_steps: bool,
    receipt: Option<Receipt>,
    copied: Option<&'static str>,
    pin: String,
    endpoint: String,
    error: Option<&'static str>,
}
impl Wizard {
    fn new() -> Self {
        Self {
            user: "root".into(),
            port: "22".into(),
            has_package: crate::provision::has_server_package(),
            ..Self::default()
        }
    }
    fn display_name(&self) -> &str {
        if self.name.trim().is_empty() { "Мой сервер" } else { self.name.trim() }
    }
    fn pasting_invite(&self) -> bool {
        self.page == Page::Select && self.invited && !self.use_local
    }
    fn target(&self) -> Result<Target, &'static str> {
        if self.name.chars().count() > 48 || self.name.chars().any(char::is_control) {
            return Err("Введите название сервера — до 48 символов.");
        }
        if self.name.contains(['$', '\\', '"', '\'', '`', '#']) {
            return Err("Выберите простое имя сервера без специальных символов.");
        }
        if !self.port.bytes().all(|b| b.is_ascii_digit()) || self.port.parse::<u16>().unwrap_or(0) == 0 {
            return Err("Укажите порт SSH от 1 до 65535.");
        }
        if self.method == Login::Sudo
            && (self.user.eq_ignore_ascii_case("root") || self.user.is_empty() || self.user.len() > 64)
        {
            return Err("Для sudo укажите пользователя, отличного от root.");
        }
        let t = Target {
            host: self.host.clone(),
            port: self.port.parse().map_err(|_| "Проверьте порт SSH.")?,
            user: if self.method == Login::RootKey { "root".into() } else { self.user.clone() },
            method: if self.method == Login::Password { Method::Password } else { Method::Key },
        };
        if !t.valid() || t.user.len() > 64 {
            return Err("Проверьте адрес без протокола и имя пользователя SSH.");
        }
        Ok(t)
    }
    fn begin_preview(&mut self) -> Result<(Target, Rc<()>, tokio::sync::oneshot::Receiver<()>), &'static str> {
        if self.page != Page::Details || self.method != Login::Password {
            return Err("Проверьте параметры VPS.");
        }
        let target = self.target()?;
        self.invalidate();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cancel = Some(tx);
        self.page = Page::Fetching;
        Ok((target, self.ticket.clone(), rx))
    }
    fn finish_preview(
        &mut self,
        ticket: &Rc<()>,
        target: Target,
        result: Result<(std::net::IpAddr, [u8; 32]), &'static str>,
    ) {
        if self.page != Page::Fetching
            || !Rc::ptr_eq(ticket, &self.ticket)
            || self.target().ok().as_ref() != Some(&target)
        {
            return;
        }
        self.cancel = None;
        match result {
            Ok((ip, digest)) => {
                self.preview = Some(HostPreview { target, ip, digest, confirmed: false });
                self.page = Page::Compare;
            }
            Err(msg) => {
                self.back();
                self.error = Some(msg);
            }
        }
    }
    fn dispatch(&mut self) -> Option<(Provision, AttemptId, tokio::sync::oneshot::Receiver<()>)> {
        if self.page == Page::Compare {
            let preview = self.preview.as_ref()?;
            if !preview.confirmed || self.target().ok().as_ref() != Some(&preview.target) {
                return None;
            }
            let mut flow = Provision::new(preview.target.clone());
            self.attempt = Some(flow.begin_check(preview.digest).ok()?);
            self.pending = Some(flow);
        } else if self.page != Page::AwaitingHost {
            return None;
        }
        if self.target().ok().as_ref() != Some(self.pending.as_ref()?.target()) {
            return None;
        }
        let flow = self.pending.take()?;
        let id = self.attempt.take()?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.cancel = Some(tx);
        self.page = Page::Checking;
        Some((flow, id, rx))
    }
    fn clear_consent(&mut self) {
        self.ticket = Rc::new(());
        self.confirm_install = false;
        self.docker_consent = false;
        self.root_reminder = false;
        self.show_password_steps = false;
    }
    fn verified_plan(&self) -> Option<&Inspection> {
        let info = self.report.as_ref()?;
        (self.page == Page::Plan
            && self.has_package
            && info.plan().is_some()
            && info.installable()
            && self.target().ok().as_ref() == Some(info.flow.target()))
        .then_some(info)
    }
    fn consented(&self) -> bool {
        self.confirm_install
            && self.verified_plan().is_some_and(|info| match info.docker {
                Docker::Ready => true,
                Docker::Absent => self.docker_consent,
                _ => false,
            })
    }
    fn take_install(&mut self, ticket: &Rc<()>) -> Option<(Inspection, String, bool)> {
        if !Rc::ptr_eq(ticket, &self.ticket) || !self.consented() {
            return None;
        }
        let info = self.report.take()?;
        let packages = info.docker == Docker::Absent && self.docker_consent;
        self.root_reminder &= self.method == Login::Password;
        self.page = Page::Installing;
        self.error = None;
        Some((info, self.display_name().to_owned(), packages))
    }
    fn finish_install(&mut self, ticket: &Rc<()>, outcome: Result<Receipt, &'static str>) {
        if self.page != Page::Installing || !Rc::ptr_eq(ticket, &self.ticket) {
            return;
        }
        match outcome {
            Ok(receipt) => {
                self.receipt = Some(receipt);
                self.page = Page::Installed;
            }
            Err(message) => {
                self.invalidate();
                self.page = Page::Failed;
                self.error = Some(message);
            }
        }
    }
    fn invalidate(&mut self) {
        self.invitation = None;
        self.clear_consent();
        self.cancel = None;
        self.attempt = None;
        self.report = None;
        self.error = None;
        self.pending = None;
        self.fingerprint.clear();
        self.preview = None;
        self.endpoint.clear();
    }
    fn back(&mut self) {
        let page = self.page;
        if matches!(page, Page::Installing | Page::Installed | Page::Open) {
            return;
        }
        if page == Page::Review && self.receipt.is_some() {
            self.page = Page::Installed;
            self.invited = false;
            self.error = None;
            self.pin.clear();
            self.endpoint.clear();
            return;
        }
        if page == Page::Plan {
            self.clear_consent();
            self.page = Page::Report;
            return;
        }
        let auto = self.preview.is_some();
        self.invalidate();
        self.page = match page {
            Page::Trust | Page::Fetching | Page::Compare => Page::Details,
            Page::Checking | Page::Report if auto => Page::Details,
            Page::Failed if self.method == Login::Password => Page::Details,
            Page::AwaitingHost | Page::Checking | Page::Report | Page::Failed => Page::Trust,
            Page::Review => Page::Select,
            _ => {
                *self = Self::new();
                Page::Home
            }
        };
    }
    fn advance(&mut self) -> Result<(), &'static str> {
        self.error = None;
        match self.page {
            Page::Details => {
                self.target()?;
                self.page = Page::Trust;
            }
            Page::Trust => {
                let invalid = "Нужен отпечаток ключа хоста в формате SHA256:… из панели провайдера.";
                let value = self.fingerprint.trim().strip_prefix("SHA256:").ok_or(invalid)?;
                let digest: [u8; 32] =
                    STANDARD_NO_PAD.decode(value).map_err(|_| invalid)?.try_into().map_err(|_| invalid)?;
                let mut flow = Provision::new(self.target()?);
                self.attempt = Some(flow.begin_check(digest).map_err(|_| "Проверьте параметры VPS.")?);
                self.pending = Some(flow);
                self.page = Page::AwaitingHost;
            }
            Page::Report if self.report.is_some() => {
                self.clear_consent();
                self.page = Page::Plan;
                self.root_reminder = self.method == Login::Password && self.verified_plan().is_some();
            }
            Page::Installed => {
                let missing = "Профиль сервера недоступен. Сохраните оба кода перед выходом.";
                let receipt = self.receipt.as_ref().ok_or(missing)?;
                self.endpoint = server_profile::preview(&receipt.pin).map_err(|_| missing)?;
                self.pin.clone_from(&receipt.pin);
                self.invited = true;
                self.page = Page::Review;
            }
            Page::Select => {
                if self.pasting_invite() {
                    let pending = self.invitation.as_ref().ok_or("Сначала вставьте приглашение от друга.")?;
                    self.pin = pending.save()?;
                }
                self.endpoint = server_profile::preview(&self.pin)
                    .map_err(|_| "Проверьте идентификатор и наличие профиля на компьютере.")?;
                self.page = Page::Review;
            }
            Page::Review => {
                if server_profile::activate_pin(self.pin.clone()).is_err() {
                    self.back();
                    return Err("Профиль недоступен или изменился. Повторите проверку.");
                }
                self.receipt = None;
                self.page = Page::Open;
            }
            _ => {}
        }
        Ok(())
    }
}

const CSS: &str = r#"
.vk-setup {display:flex;align-items:stretch;padding:16px;}
.vk-setup .box25 {display:flex;flex-direction:column;flex:1 1 0;min-width:0;background:var(--bg-1);border:1px solid var(--border);border-radius:18px;overflow:hidden;}
.vk-setup .line25 {display:flex;align-items:center;gap:12px;}
.vk-setup .bar25 {padding:0 24px;flex:0 0 64px;border-bottom:1px solid var(--border);}
.vk-setup .body25 {display:flex;flex:1 1 0;min-height:0;}
.vk-setup .rail25 {display:flex;flex-direction:column;flex:0 0 235px;overflow-y:auto;gap:8px;padding:16px 14px;background:#0e2040;border-right:1px solid var(--border);}
.vk-setup .step25 {height:46px;flex-shrink:0;color:var(--text-3);padding:0 10px;border-radius:10px;font-size:0.88rem;font-weight:600;}
.vk-setup .step25.chosen {color:var(--accent-text);background:var(--accent-soft);}
.vk-setup .number25 {display:flex;align-items:center;justify-content:center;border:1px solid var(--border-strong);border-radius:16px;width:28px;height:28px;}
.vk-setup .chosen .number25 {background:var(--accent);color:white;}
.vk-setup .caption25 {color:var(--text-3);font-size:0.85rem;line-height:1.35;}
.vk-setup .pane25 {display:flex;flex-direction:column;flex:1 1 0;min-width:0;padding:20px 26px;gap:12px;overflow-y:auto;}
.vk-setup .pane25 > * {flex-shrink:0;}
.vk-setup .home25 {padding:16px 32px;}
.vk-setup .home25 .pane25 {padding:16px 22px;gap:16px;min-height:0;}
.vk-setup .option25 {flex:1 0 auto;height:auto;min-height:70px;padding:12px 16px;justify-content:flex-start;background:var(--bg-3);gap:15px;}
.vk-setup .option25:hover {background:var(--bg-active);}
.vk-setup .stack25 {display:flex;flex-direction:column;gap:5px;text-align:left;min-width:0;}
.vk-setup .label25 {font-size:0.83rem;color:var(--text-2);font-weight:600;}
.vk-setup .input {min-width:0;overflow:hidden;white-space:nowrap;padding:8px 11px;}
.vk-setup .mode25 {flex:1 1 0;padding:0 5px;background:var(--bg-3);font-size:0.86rem;}
.vk-setup .mode25.selected25 {color:var(--accent-text);border:1px solid var(--green);background:var(--accent-soft);}
.vk-setup .button:focus,.vk-setup input:focus {outline:2px solid var(--accent-text);outline-offset:1px;}
.vk-setup .foot25 {flex:0 0 70px;border-top:1px solid var(--border);padding:0 22px;}
.vk-setup .summary25 {padding:14px;background:var(--bg-3);border-radius:10px;overflow-wrap:anywhere;}
.vk-setup .h25 {font-size:1.28rem;font-weight:700;}
.vk-setup .consent29 {justify-content:flex-start;text-align:left;height:auto;min-height:38px;padding:8px 12px;font-size:0.88rem;}
.vk-setup .paste27 {height:72px;width:100%;min-width:0;padding:0 16px;justify-content:space-between;gap:12px;border:1px solid var(--border-strong);background:var(--bg-3);}
.vk-setup .paste27:hover {border-color:var(--accent-text);background:var(--bg-active);}
.vk-setup .paste27 .paste-action {color:var(--accent-text);font-weight:600;}
.vk-setup .local27 {align-self:flex-start;gap:8px;font-size:0.88rem;}
.vk-setup .action29 {align-self:flex-start;max-width:100%;font-size:0.9rem;}
.vk-setup .foot25 .caption25 {min-width:0;overflow-wrap:anywhere;}
.vk-setup .foot25 .button {flex-shrink:0;}
@media (min-width:1050px) {
    .vk-setup .home25 .pane25 {gap:20px;}
    .vk-setup .option25 {padding:16px 28px;gap:22px;font-size:1.15rem;}
    .vk-setup .option25 .caption25 {font-size:0.95rem;}
    .vk-setup .paste27 {height:96px;}
    .vk-setup .body25 .pane25 {gap:20px;padding:32px 38px;}
}
@media (max-width:600px) {
    .vk-setup .home25 {padding:0;}
    .vk-setup .home25 .pane25 {padding:12px;gap:10px;}
    .vk-setup .bar25 {padding:0 14px;gap:8px;}
    .vk-setup .option25 {padding:10px 12px;gap:10px;}
    .vk-setup .paste27 {height:auto;min-height:72px;padding:10px;gap:6px;}
    .vk-setup .paste-action {flex-shrink:0;}
    .vk-setup .foot25 .button {padding:0 10px;}
    .vk-setup .foot25 .caption25 {max-height:62px;overflow-y:auto;}
}
@media (max-width:850px) {
    .vk-setup .rail25 {display:none;}
    .vk-setup .pane25 {padding:16px;}
    .vk-setup .foot25 {padding:0 12px;gap:8px;}
}
"#;

fn start_preview(mut wizard: Signal<Wizard>) {
    let (target, ticket, mut cancel) = {
        let mut w = wizard.write();
        if w.page != Page::Details {
            return;
        }
        match w.begin_preview() {
            Ok(request) => request,
            Err(message) => {
                w.error = Some(message);
                return;
            }
        }
    };
    spawn(async move {
        tokio::select! { biased;
            _ = &mut cancel => {},
            outcome = crate::provision::preview_host(&target) => {
                wizard.write().finish_preview(&ticket, target, outcome);
            }
        }
    });
}
fn start_check(mut wizard: Signal<Wizard>, ticket: Rc<()>) {
    let (flow, id, mut cancel, ip) = {
        let mut w = wizard.write();
        if !Rc::ptr_eq(&ticket, &w.ticket) {
            return;
        }
        let Some(request) = w.dispatch() else {
            return;
        };
        (request.0, request.1, request.2, w.preview.as_ref().map(|p| p.ip))
    };
    spawn(async move {
        tokio::select! {biased;
            _=&mut cancel=>{},
            outcome=crate::provision::check(flow,id,ip)=>{
                let mut w=wizard.write();
                // No yield between choosing this branch and applying its result.
                if w.page!=Page::Checking || !Rc::ptr_eq(&ticket, &w.ticket){return;}
                w.cancel=None;
                match outcome {
                    Ok(info)=>{w.report=Some(info);w.page=Page::Report;}
                    Err(message)=>{w.back();w.error=Some(message);}
                }
            }
        }
    });
}
fn start_install(mut wizard: Signal<Wizard>, ticket: Rc<()>) {
    let Some((info, name, packages)) = wizard.write().take_install(&ticket) else {
        return;
    };
    spawn(async move {
        let outcome = crate::provision::install(info, name, packages).await;
        wizard.write().finish_install(&ticket, outcome);
    });
}
fn next(mut wizard: Signal<Wizard>, from: Page) {
    if wizard.peek().page != from {
        return;
    }
    if from == Page::Details && wizard.peek().method == Login::Password {
        start_preview(wizard);
        return;
    }
    let mut w = wizard.write();
    if let Err(message) = w.advance() {
        w.error = Some(message);
    }
}

#[derive(Clone, Copy)]
pub(super) struct InviteEntry(bool);
pub(super) fn by_invitation() -> bool {
    try_consume_context::<InviteEntry>().is_some_and(|entry| entry.0)
}
#[component]
pub fn FirstRun() -> Element {
    let wizard = use_signal(Wizard::new);
    if wizard.read().page == Page::Open {
        return rsx! {SelectedServer{invited:wizard.read().invited}};
    }
    screen(wizard)
}
#[component]
fn SelectedServer(invited: bool) -> Element {
    use_context_provider(|| InviteEntry(invited));
    use_hook(|| {
        crate::diagnostics::init();
        crate::i18n::set_language(crate::settings::Settings::load().appearance.language);
    });
    rsx! {super::Launch{}}
}
fn screen(mut wizard: Signal<Wizard>) -> Element {
    let w = wizard.read();
    let page = w.page;
    let page_key = page as u8;
    let existing = matches!(page, Page::Select | Page::Review);
    let ticket = w.ticket.clone();
    let steps: &[&str] = if w.receipt.is_some() && page == Page::Review {
        &["Сервер готов", "Подтверждение"]
    } else if w.invited {
        &["Приглашение", "Подтверждение"]
    } else if existing {
        &["Локальный профиль", "Подтверждение"]
    } else {
        &["Доступ к VPS", "Проверка VPS", "План установки", "Завершение"]
    };
    let index = match page {
        Page::Fetching
        | Page::Compare
        | Page::Trust
        | Page::AwaitingHost
        | Page::Checking
        | Page::Report
        | Page::Review => 1,
        Page::Plan => 2,
        Page::Installing | Page::Installed | Page::Failed => 3,
        _ => 0,
    };
    let title = if page == Page::Home {
        "Начало работы"
    } else if w.receipt.is_some() {
        "Свой сервер"
    } else if w.invited {
        "По приглашению"
    } else if existing {
        "Подключение"
    } else {
        "Свой сервер"
    };
    let primary = match page {
        Page::Details if w.method == Login::Password => "Получить отпечаток",
        Page::Details => "Далее",
        Page::Trust => "Далее",
        Page::Report => "План установки",
        Page::Select if w.invited => "Продолжить",
        Page::Select => "Проверить профиль",
        Page::Review if w.invited => "К вводу кода",
        Page::Review => "Открыть сервер",
        _ => "",
    };
    let note = if page == Page::Installed {
        "После перехода ко входу эти кнопки исчезнут. Сохраните оба кода отдельно."
    } else if existing {
        "Подключайтесь только к знакомому серверу. Сверьте его адрес перед входом."
    } else {
        "Доступ по SSH нужен только для настройки. Друзья войдут по приглашению."
    };
    rsx! {
        div{class:"root theme-dark vk-setup",onkeydown:move |e| {
            if e.key()==Key::Escape {wizard.write().back();}
            else if wizard.peek().pasting_invite() && paste_shortcut(&e) {
                e.prevent_default();
                if !e.is_auto_repeating() {import_invitation(wizard);}
            }
        },
            style{{super::STYLE}} style{{CSS}}
            div{class:if page==Page::Home{"box25 home25"}else{"box25"},
                div{class:"line25 bar25", Logo{size:35} span{class:"wordmark","Vorkiri"} span{class:"caption25","{title}"}}
                if page==Page::Home {
                    div{class:"pane25",
                        h1{class:"h25","Как начнём?"}
                        button{id:"existing-server",class:"button option25",onclick:move |_|if wizard.peek().page==Page::Home {wizard.write().page=Page::Select;},
                            Svg{icon:Icon::LogIn,size:23}
                            div{class:"stack25",span{"Подключить существующий сервер"} span{class:"caption25","Открыть локальный профиль и перейти ко входу"}}
                        }
                        button{id:"create-server",class:"button option25",onclick:move |_|if wizard.peek().page==Page::Home {wizard.write().page=Page::Details;},
                            Svg{icon:Icon::CirclePlus,size:23}
                            div{class:"stack25",span{"Создать свой сервер"} span{class:"caption25",if w.has_package{"Подготовить параметры VPS по шагам"}else{"Для установки нужен комплект Owner"}}}
                        }
                        button{id:"join-invite",class:"button option25",onclick:move |_|{let mut f=wizard.write();if f.page==Page::Home {f.invited=true;f.page=Page::Select;}},
                            Svg{icon:Icon::UserPlus,size:23}
                            div{class:"stack25",span{"Присоединиться по приглашению"} span{class:"caption25","Вставить приглашение от друга"}}
                        }
                    }
                }else{
                    div{class:"body25",
                        div{id:"setup-steps",class:"rail25",
                            for (i,label) in steps.iter().enumerate(){
                                div{class:if i==index{"line25 step25 chosen"}else{"line25 step25"},
                                    div{class:"number25","{i + 1}"} span{"{label}"}
                                }
                            }
                            div{class:"caption25",style:"padding:8px 8px 0;","{note}"}
                        }
                        // A key on a static child doesn't reset Blitz's scroll offset. Make the
                        // pane a keyed root; keep the rail and footer mounted across steps.
                        {rsx! {
                            div{key:"{page_key}",id:"setup-pane",class:"pane25",
                                {match page {
                                    Page::Details=>details(wizard),
                                    Page::Fetching|Page::Compare=>compare_host(wizard),
                                    Page::Trust|Page::AwaitingHost|Page::Checking=>trust(wizard),
                                    Page::Report|Page::Plan=>inspection(wizard),
                                    Page::Installing|Page::Installed|Page::Failed=>installation(wizard),
                                    Page::Select|Page::Review=>select_profile(wizard),
                                    _=>rsx!{}
                                }}
                            }
                        }}
                    }
                    div{class:"line25 foot25",
                        if !matches!(page,Page::Installing|Page::Installed) {
                            button{id:"setup-back",class:"button ghost",onclick:move |_|if wizard.peek().page==page {wizard.write().back();},if matches!(page,Page::Fetching|Page::Checking){"Отмена"}else{"Назад"}}
                        }
                        if let Some(message)=w.error.filter(|_|page!=Page::Failed){
                            div{id:"setup-error",role:"alert",class:"caption25",style:"color:var(--red);flex:1;","{message}"}
                        }else{
                            div{class:"caption25",style:"flex:1;",role:"status",
                                if page==Page::Installed {
                                    {w.copied.unwrap_or("Для входа скопируйте код владельца последним.")}
                                }else if page==Page::Installing {
                                    "Установка идёт. Не закрывайте Vorkiri."
                                }else if page==Page::Plan && w.verified_plan().is_some() && !w.consented() {
                                    "Подтвердите изменения в конце плана."
                                }else if !existing && page!=Page::Failed {
                                    "Установка не запускалась."
                                }
                            }
                        }
                        if page==Page::Compare || page==Page::AwaitingHost {
                            button{id:"check-vps",class:"button primary",disabled:page==Page::Compare && !w.preview.as_ref().is_some_and(|p| p.confirmed),onclick:move |_|start_check(wizard,ticket.clone()),"Проверить VPS"}
                        }else if page==Page::Fetching {
                            span{class:"caption25","Без входа"}
                        }else if page==Page::Checking {
                            span{class:"caption25","Только чтение"}
                        }else if page==Page::Plan && w.verified_plan().is_some() {
                            button{id:"install-vps",class:if w.consented(){"button primary"}else{"button busy"},
                                disabled:!w.consented(), onclick:move |_|start_install(wizard,ticket.clone()),"Установить на VPS"}
                        }else if page==Page::Installed {
                            button{id:"enter-owner",class:"button primary",onclick:move |_|next(wizard,Page::Installed),"Войти как владелец"}
                        }else if !primary.is_empty(){
                            button{id:"setup-next",class:"button primary",onclick:move |_|next(wizard,page),"{primary}"}
                        }else if page!=Page::Installing {
                            button{id:"setup-home",class:"button",onclick:move |_|if wizard.peek().page==page {wizard.set(Wizard::new());},"К началу"}
                        }
                    }
                }
            }
        }
    }
}

fn details(mut wizard: Signal<Wizard>) -> Element {
    let w = wizard.read();
    let help = match w.method {
        Login::Password => {
            if w.user == "root" {
                "Пароль вводится в Windows OpenSSH после сверки сервера."
            } else {
                "Без root доступна только проверка, без установки."
            }
        }
        Login::RootKey => "Для root используется стандартный ключ id_ed25519 без запроса пароля.",
        Login::Sudo => "Вход по ключу id_ed25519. Проверка не запрашивает права sudo.",
    };
    rsx! {
        div{class:"stack25",h1{class:"h25","Доступ к VPS"} if w.has_package {
                span{class:"caption25","Укажите сервер, на котором будет работать Vorkiri."}
            }else{
                span{id:"package-note",class:"caption25","Сейчас доступна только проверка VPS. Для установки нужен Vorkiri Owner."}
            }}
        div{class:"line25",
            div{class:"stack25",style:"flex:1 1 0;",label{class:"label25",r#for:"vps-host","Адрес VPS"}
                input{id:"vps-host",class:"input",r#type:"text",placeholder:"IP-адрес или имя хоста",value:"{w.host}",
                    oninput:move|e|{let mut f=wizard.write();if f.page!=Page::Details{return;}f.invalidate();f.host=e.value();}}
            }
            div{class:"stack25",style:"width:125px;",label{class:"label25",r#for:"vps-port","Порт SSH"}
                input{id:"vps-port",class:"input",r#type:"text",value:"{w.port}",
                    oninput:move|e|{let mut f=wizard.write();if f.page!=Page::Details{return;}f.invalidate();f.port=e.value();}}
            }
        }
        div{class:"line25",
            div{class:"stack25",style:"flex:1 1 0;",label{class:"label25",r#for:"vps-name","Название сервера"}
                input{id:"vps-name",class:"input",r#type:"text",placeholder:"Мой сервер",value:"{w.name}",
                    oninput:move|e|{let mut f=wizard.write();if f.page!=Page::Details{return;}f.invalidate();f.name=e.value();}}
            }
            if w.method==Login::Password {
                div{class:"stack25",style:"width:125px;",label{class:"label25",r#for:"vps-login","Логин SSH"}
                    input{id:"vps-login",class:"input",r#type:"text",value:"{w.user}",
                        oninput:move|e|{let mut f=wizard.write();if f.page==Page::Details && f.method==Login::Password {f.invalidate();f.user=e.value();}}}
                }
            }
        }
        div{class:"stack25",span{class:"label25","Способ входа"}
            div{class:"line25",role:"group",aria_label:"Способ входа по SSH",
                for (id,m,label) in [("root-pass",Login::Password,"Пароль"),("root-key",Login::RootKey,"Ключ SSH"),("sudo-key",Login::Sudo,"С sudo")] {
                    button{id:id,class:if w.method==m{"button mode25 selected25"}else{"button mode25"},
                        aria_pressed:if w.method==m{"true"}else{"false"},onclick:move |_|{
                            let mut f=wizard.write();
                            if f.page != Page::Details || f.method == m { return; }
                            f.invalidate();
                            f.user = if m == Login::Sudo { String::new() } else { "root".into() };
                            f.method = m;
                        },"{label}"}
                }
            }
        }
        if w.method==Login::Sudo{
            div{class:"line25",label{class:"label25",r#for:"sudo-name","Пользователь"}
                input{id:"sudo-name",class:"input",style:"flex:1 1 0;",r#type:"text",value:"{w.user}",
                    oninput:move|e|{let mut f=wizard.write();if f.page!=Page::Details{return;}f.invalidate();f.user=e.value();}}
            }
        }
        div{class:"caption25","{help}"}
    }
}
fn compare_host(mut wizard: Signal<Wizard>) -> Element {
    let w = wizard.read();
    let Some(p) = w.preview.as_ref() else {
        return rsx! {div{id:"fetching-host",role:"status","Получаем отпечаток ED25519 без входа на VPS…"}};
    };
    let ticket = w.ticket.clone();
    let digest = STANDARD_NO_PAD.encode(p.digest);
    let checked = p.confirmed;
    rsx! {
        h1{class:"h25","Это ваш сервер?"}
        div{class:"stack25 summary25",
            span{class:"caption25","{p.target.user} · {p.ip} · порт {p.target.port} · ED25519"}
            span{id:"host-digest",style:"font-family:monospace;font-size:0.86rem;overflow-wrap:anywhere;","SHA256:{digest}"}
        }
        span{class:"caption25","Сравните весь отпечаток с данными хостера. Если в панели его нет, выполните в консоли хостера:"}
        span{class:"caption25",style:"overflow-wrap:anywhere;","ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub"}
        button{id:"confirm-host",role:"checkbox",aria_checked:if checked{"true"}else{"false"},class:"button consent29",
            onclick:move |_| {
                let mut f=wizard.write();
                if f.page == Page::Compare && Rc::ptr_eq(&ticket, &f.ticket)
                    && let Some(p) = f.preview.as_mut() {
                    p.confirmed = !p.confirmed;
                }
            },
            span{class:if checked{"checkbox on"}else{"checkbox"}, if checked {Svg{icon:Icon::Check,size:13}}}
            span{"Отпечаток совпадает с данными хостера"}
        }
        span{class:"caption25","Если не совпадает, нажмите «Назад». Пароль вводите только в окне Windows OpenSSH после сверки."}
    }
}
fn trust(mut wizard: Signal<Wizard>) -> Element {
    let w = wizard.read();
    let name = w.display_name();
    rsx! {
        h1{class:"h25","Сверка ключа хоста"}
        div{class:"stack25 summary25",span{"{name}"} span{class:"caption25","{w.host} · порт {w.port}"}}
        if w.page==Page::Trust {
            span{class:"caption25","Скопируйте отпечаток ключа хоста из консоли провайдера. Не вводите пароль или содержимое закрытого ключа."}
            div{class:"stack25",label{class:"label25",r#for:"host-pin","Ожидаемый отпечаток SHA-256"}
                input{id:"host-pin",class:"input",placeholder:"SHA256:…",r#type:"text",oninput:move|e|{let mut f=wizard.write();if f.page==Page::Trust {f.error=None;f.fingerprint=e.value();}}}
            }
            span{class:"caption25","Нужен отпечаток ED25519. Сеть не используется до нажатия «Проверить VPS»."}
        }else if w.page==Page::Checking {
            div{id:"vps-busy",class:"line25",Svg{icon:Icon::Shield,size:20} span{"Проверяем ключ хоста и параметры VPS…"}}
            if w.method==Login::Password {
                div{class:"caption25","Проверка ждёт входа в отдельном окне Windows OpenSSH. Её можно отменить."}
            }else{
                div{class:"caption25","Можно отменить проверку. Пароль не запрашивается."}
            }
        }else{
            div{id:"host-pending",class:"line25",Svg{icon:Icon::Shield,size:20} span{"Формат верный. Ключ сервера ещё не сверен."}}
            if w.method==Login::Password {
                div{class:"caption25","После сверки ED25519 Windows OpenSSH запросит пароль в отдельном окне. Только проверка, без установки."}
            }else{
                span{class:"caption25","После сверки ED25519 подключимся с ключом id_ed25519. Проверим ОС, память, диск, Docker, каталоги и порты. Ничего не установим."}
            }
        }
    }
}
fn inspection(wizard: Signal<Wizard>) -> Element {
    use crate::provision::{DISK_BUDGET, LITE_AVAILABLE, LITE_RAM, STANDARD_RAM};
    let w = wizard.read();
    let Some(info) = w.report.as_ref() else {
        return rsx! {};
    };
    let Some(state) = info.flow.report() else {
        return rsx! {};
    };
    let plan = info.plan();
    let docker = info.docker.label();
    let address = format!("{} · SSH {}", w.host, w.port);
    let resources =
        format!("{} vCPU · {} МиБ ОЗУ (доступно {}) · {} МиБ на диске", info.cpu, info.ram, info.available, info.disk);
    let result = if plan.is_none() {
        "Установка заблокирована"
    } else {
        "Предварительная проверка пройдена"
    };
    rsx! {
        if w.page==Page::Report {
            div{class:"stack25",h1{id:"check-result",class:"h25","{result}"}
                span{class:"caption25","Ключ хоста сверен · {address}"}}
            div{class:"stack25 summary25",
                span{"{info.system}"} span{class:"caption25","{resources}"}
                span{id:"docker-status",style:if info.docker==Docker::Ready{"color:var(--green)"}else if plan.is_some(){"color:var(--text-2)"}else{"color:var(--red)"},"{docker}"}
            }
            if let Some(profile)=plan {
                span{id:"plan-profile","Рекомендуемый профиль: {profile.label()}"}
            }else if info.ram<LITE_RAM || info.available<LITE_AVAILABLE {
                span{id:"ram-warning",class:"caption25","Мало памяти даже для Lite: нужно от {LITE_RAM} МиБ ОЗУ, из них доступно не менее {LITE_AVAILABLE} МиБ."}
            }else if info.ram<STANDARD_RAM {
                span{id:"ram-warning",class:"caption25","Мало памяти для Standard (от {STANDARD_RAM} МиБ). Для Lite памяти хватает, но есть другие препятствия."}
            }
            if info.disk<DISK_BUDGET {span{id:"disk-warning",class:"caption25","Для плана нужно не менее {DISK_BUDGET} МиБ свободного места в /opt."}}
            if !state.os_supported {span{class:"caption25","Проверка рассчитана на Ubuntu 24.04 x64."}}
            if state.access!=sivryn_client_core::provision::Access::Root {span{class:"caption25","Вход без root. Права sudo не проверялись."}}
            else if !state.directory_free {span{class:"caption25","Найдены каталоги, службы, контейнеры или тома проекта. Повторный запуск запрещён."}}
            if state.ports_free {span{class:"caption25","Порты приложения на VPS свободны. Доступ извне не проверялся."}}
            else {span{class:"caption25","Конфликт портов. Существующие службы не изменены."}}
        }else{
            h1{id:"install-plan",class:"h25","План установки"}
            span{class:"caption25","{address}"}
            if plan.is_none() && info.docker!=Docker::Ready {span{class:"caption25","Проверьте Docker и плагин Compose."}}
            if let Some(profile)=plan {
                {profile_preview(profile, info.ram, info.available)}
            }else{
                span{id:"plan-blocked",class:"caption25","Устраните замечания и повторите проверку. Этот план нельзя запустить."}
            }
            div{class:"stack25 summary25",
                span{"Новый проект в /opt/vorkiri"}
                span{class:"caption25","После подтверждения VPS скачает из Docker Hub закреплённые версии Debian, PostgreSQL, nginx и LiveKit. Для сборки образа API и установки нужен доступ VPS к Docker Hub."}
                span{class:"caption25","Создадим отдельные тома для данных и настроим ежедневное резервное копирование."}
                span{class:"caption25","Опубликуем порты: 18443 TCP (шлюз mTLS), 7881 TCP и 7882 UDP (LiveKit). PostgreSQL и API останутся внутри сети проекта."}
                span{class:"caption25","Windows подключится к VPS напрямую по SSH и mTLS. Настройки межсетевого экрана, SSH и nginx не меняем."}
                if info.docker==Docker::Absent {
                    span{class:"caption25","Docker отсутствует. С отдельного разрешения автоматически установим пакеты Docker и Compose."}
                }
            }
            if w.verified_plan().is_some() {
                if w.method==Login::Password {
                    {consent_button(wizard, Consent::Reminder)}
                }
                if info.docker==Docker::Absent {
                    {consent_button(wizard, Consent::Docker)}
                }
                {consent_button(wizard, Consent::Install)}
            }else if plan.is_some() && !w.has_package {
                span{id:"package-note",class:"caption25","Для установки закройте Vorkiri и запустите установщик Owner. Повторите проверку после обновления."}
            }else if plan.is_some(){
                span{class:"caption25","Только предварительный план. Для установки проверьте VPS по SSH через IPv4 с правами root."}
            }
        }
    }
}
#[derive(Clone, Copy)]
enum Consent {
    Docker,
    Install,
    Reminder,
}
fn consent_button(mut wizard: Signal<Wizard>, choice: Consent) -> Element {
    let w = wizard.read();
    let ticket = w.ticket.clone();
    let (id, checked, text) = match choice {
        Consent::Docker => ("docker-consent", w.docker_consent, "Разрешаю установку пакетов Docker и Compose"),
        Consent::Install => ("confirm-install", w.confirm_install, "Подтверждаю установку и публикацию трёх портов"),
        Consent::Reminder => ("root-reminder", w.root_reminder, "Предложить сменить пароль root после установки"),
    };
    rsx! {
        button{id:id,role:"checkbox",aria_checked:if checked{"true"}else{"false"},class:"button consent29",
            onclick:move |_| {
                let mut w=wizard.write();
                if !Rc::ptr_eq(&ticket,&w.ticket) || w.verified_plan().is_none() {return;}
                match choice {
                    Consent::Docker => w.docker_consent=!w.docker_consent,
                    Consent::Install => w.confirm_install=!w.confirm_install,
                    Consent::Reminder => w.root_reminder=!w.root_reminder,
                }
            },
            span{class:if checked{"checkbox on"}else{"checkbox"}, if checked {Svg{icon:Icon::Check,size:13}}}
            span{"{text}"}
        }
    }
}
fn profile_preview(profile: crate::provision::PlanProfile, ram: u32, available: u32) -> Element {
    use crate::provision::{LITE_AVAILABLE, LITE_RAM, PlanProfile, STANDARD_AVAILABLE, STANDARD_RAM};
    let reason = match profile {
        PlanProfile::Lite if ram >= STANDARD_RAM => format!(
            "Доступно {available} МиБ. Для Standard нужно {STANDARD_AVAILABLE} МиБ доступной памяти, для Lite — {LITE_AVAILABLE} МиБ."
        ),
        PlanProfile::Lite => format!(
            "{ram} МиБ ОЗУ меньше порога Standard ({STANDARD_RAM} МиБ). Для Lite нужно от {LITE_RAM} МиБ. Доступно {available} МиБ при минимуме {LITE_AVAILABLE} МиБ."
        ),
        PlanProfile::Standard => {
            format!(
                "{ram} МиБ ОЗУ достаточно для Standard. Доступно {available} МиБ при минимуме {STANDARD_AVAILABLE} МиБ."
            )
        }
    };
    let limits = profile.limits();
    rsx! {
        div{class:"stack25 summary25",
            span{id:"plan-profile","Рекомендуемый профиль: {profile.label()}"}
            span{id:"plan-reason",class:"caption25","{reason}"}
            span{id:"plan-budget",class:"caption25","Сумма лимитов контейнеров: {limits.total_mib()} МиБ. Это не прогноз расхода ОЗУ."}
            span{id:"plan-limits",class:"caption25","Лимиты в МиБ: PostgreSQL {limits.pg_mib} · API {limits.api_mib} · LiveKit {limits.rtc_mib} · шлюз {limits.edge_mib}"}
        }
    }
}
// Do not use the menu's fire-and-forget copy helper: it logs errors and cannot
// tell the owner when copying failed. Tests never open the system clipboard.
#[cfg(test)]
thread_local! {
    static TEST_CLIP: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
fn copy_pass(mut wizard: Signal<Wizard>, owner: bool) {
    let mut w = wizard.write();
    if w.page != Page::Installed {
        return;
    }
    let Some(receipt) = &w.receipt else {
        return;
    };
    let code = if owner { &receipt.owner } else { &receipt.friend };
    #[cfg(not(test))]
    let ok = arboard::Clipboard::new().and_then(|mut clip| clip.set_text(code.to_owned())).is_ok();
    #[cfg(test)]
    let ok = TEST_CLIP.with(|c| {
        *c.borrow_mut() = Some(code.to_owned());
        true
    });
    w.copied = None;
    if ok {
        w.error = None;
        w.copied = Some(if owner {
            "Скопирован код владельца. Не отправляйте его другу."
        } else {
            "Скопировано приглашение для друга."
        });
    } else {
        w.error = Some("Код не скопирован. Не отправляйте содержимое буфера. Повторите попытку.");
    }
}
fn clipboard_text() -> Option<String> {
    #[cfg(not(test))]
    {
        arboard::Clipboard::new().and_then(|mut clip| clip.get_text()).ok()
    }
    #[cfg(test)]
    {
        TEST_CLIP.with(|c| c.borrow().clone())
    }
}
fn paste_shortcut(e: &KeyboardEvent) -> bool {
    e.modifiers().ctrl() && e.code() == Code::KeyV || e.modifiers().shift() && e.code() == Code::Insert
}
fn paste_pin(mut wizard: Signal<Wizard>, e: KeyboardEvent) {
    if !paste_shortcut(&e) {
        return;
    }
    // Reject a portable pass before the native text editor can display it.
    e.prevent_default();
    let mut w = wizard.write();
    if w.page != Page::Select || w.pasting_invite() || e.is_auto_repeating() {
        return;
    }
    w.invalidate();
    w.pin.clear();
    let value = clipboard_text().unwrap_or_default();
    let pin = value.trim();
    if pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()) {
        w.pin = pin.to_owned();
    } else {
        w.error = Some("Здесь нужен идентификатор SHA-256. Для кода выберите вход по приглашению.");
    }
}
fn import_invitation(mut wizard: Signal<Wizard>) {
    let mut w = wizard.write();
    if !w.pasting_invite() {
        return;
    }
    w.invalidate();
    w.pin.clear();
    let Some(value) = clipboard_text() else {
        w.error = Some("Буфер недоступен. Скопируйте приглашение ещё раз.");
        return;
    };
    match crate::handoff::prepare_pass(&value) {
        Ok(profile) => w.invitation = Some(profile),
        Err(_) => w.error = Some("Не удалось прочитать приглашение. Скопируйте его целиком."),
    }
}
fn installation(mut wizard: Signal<Wizard>) -> Element {
    let w = wizard.read();
    rsx! {
        if w.page==Page::Installing {
            h1{id:"install-busy",class:"h25",role:"status",tabindex:"-1","Устанавливаем Vorkiri…"}
            span{class:"caption25","Настройка сервера и проверка доступа могут занять несколько минут."}
            if w.method==Login::Password {
                span{class:"caption25","Запросы на вход появятся в отдельном окне Windows OpenSSH."}
            }
        }else if w.page==Page::Failed {
            h1{class:"h25","Не удалось подтвердить установку"}
            div{id:"setup-error",class:"summary25",role:"alert",{w.error.unwrap_or("Проверьте состояние VPS.")}}
            span{class:"caption25","На VPS могли остаться изменения. Проверьте их в консоли провайдера. Перед новой попыткой потребуется повторная проверка."}
        }else if w.receipt.is_some() {
            h1{class:"h25","Сервер готов"}
            if w.method==Login::Password && w.user=="root" && w.root_reminder {
                div{id:"root-guidance",class:"stack25",
                    span{class:"caption25","Сменить первоначальный пароль root от хостера?"}
                    div{class:"line25",
                        button{id:"root-how",class:"button action29",aria_expanded:if w.show_password_steps{"true"}else{"false"},
                            onclick:move |_| {
                                let mut state=wizard.write();
                                if state.page==Page::Installed && state.root_reminder { state.show_password_steps = !state.show_password_steps; }
                            },if w.show_password_steps {"Скрыть инструкцию"}else{"Как сменить пароль"}}
                        button{id:"root-later",class:"button ghost",onclick:move |_| {
                            let mut state=wizard.write();
                            if state.page==Page::Installed { state.root_reminder=false; state.show_password_steps=false; }
                        },"Позже"}
                    }
                    if w.show_password_steps {
                        div{id:"root-steps",class:"stack25 caption25 summary25",
                            span{"1. Откройте консоль восстановления в панели хостера. Проверьте, не используют ли другие программы старый пароль."}
                            span{"2. В консоли под root выполните passwd и дважды введите новый пароль. Не вводите его в Vorkiri."}
                            span{"3. Пока не закрывайте консоль. В новом сеансе SSH войдите на тот же сервер и порт с новым паролем, без ключа и агента."}
                            span{"Если войти не удалось, восстановите доступ через открытую консоль. Повторно устанавливать Vorkiri не нужно."}
                        }
                    }
                }
            }
            span{class:"caption25","Оба кода секретные. Сохраните их до входа. Каждое копирование заменяет содержимое буфера обмена."}
            div{class:"stack25",
                button{id:"copy-owner",class:"button action29",onclick:move |_|copy_pass(wizard,true),"Скопировать код владельца"}
                span{class:"caption25","Только для вас. Не отправляйте этот код другу."}
            }
            div{class:"stack25",
                button{id:"copy-friend",class:"button action29",onclick:move |_|copy_pass(wizard,false),"Скопировать приглашение для друга"}
                span{class:"caption25","Передайте лично. Другу нужно выбрать «Присоединиться по приглашению»."}
            }
        }
    }
}
fn select_profile(mut wizard: Signal<Wizard>) -> Element {
    let w = wizard.read();
    rsx! {
        if w.receipt.is_some() {
            h1{class:"h25","Вход владельца"}
        }else if w.invited {
            h1{class:"h25","Присоединиться по приглашению"}
            if w.page==Page::Select {
                if !w.use_local {
                    span{id:"invite-guide",class:"caption25","Скопируйте приглашение целиком. Нажмите на поле или используйте Ctrl+V."}
                    button{id:"import-pass",class:"button paste27",onclick:move |_|import_invitation(wizard),
                        span{id:"invite-field",class:"line25",role:"status",
                            if w.invitation.is_some(){
                                Svg{icon:Icon::Check,size:20} "Приглашение вставлено"
                            }else{
                                Svg{icon:Icon::Clipboard,size:20} "Вставьте приглашение от друга"
                            }
                        }
                        span{class:"paste-action",if w.invitation.is_some(){"Заменить"}else{"Вставить"}}
                    }
                    span{class:"caption25","Код скрыт. Нажмите «Продолжить», чтобы сохранить профиль и сверить адрес сервера до входа."}
                }
                button{id:"toggle-local",class:"button ghost local27",aria_expanded:if w.use_local{"true"}else{"false"},
                    onclick:move |_| {
                        let mut f=wizard.write();
                        if f.page==Page::Select && f.invited {
                            f.invalidate();
                            f.pin.clear();
                            f.use_local=!f.use_local;
                        }
                    },
                    Svg{icon:if w.use_local{Icon::ChevronDown}else{Icon::ChevronRight},size:16}
                    "Использовать локальный профиль"
                }
            }
        }else{
            h1{class:"h25","Подключить существующий сервер"}
        }
        if w.page==Page::Select && !w.pasting_invite(){
            span{class:"caption25","Введите идентификатор сохранённого профиля, а не приглашение."}
            div{class:"stack25",label{class:"label25",r#for:"profile-pin","Идентификатор профиля · SHA-256"}
                input{id:"profile-pin",class:"input",r#type:"text",placeholder:"64 символа",value:"{w.pin}",
                    onkeydown:move |e|paste_pin(wizard,e),
                    oninput:move|e|{let mut f=wizard.write();if f.page!=Page::Select || f.pasting_invite(){return;}f.invalidate();
                        let text=e.value();
                        let pin=text.trim();
                        if pin.len()<=64 && pin.bytes().all(|b|b.is_ascii_hexdigit()) {f.pin=pin.to_owned();}
                        else {f.pin.clear();f.error=Some("Здесь нужен только идентификатор SHA-256.");}}}
            }
            span{class:"caption25","Проверка читает только локальный файл профиля и не обращается к серверу."}
        }else if w.page==Page::Review{
            div{class:"stack25 summary25",span{class:"caption25","Адрес из проверенного профиля"} span{id:"profile-address","{w.endpoint}"}}
            if w.receipt.is_some() {
                span{class:"caption25","Проверьте адрес VPS. На экране входа вставьте код владельца. Чтобы сохранить коды или скопировать их снова, нажмите «Назад» сейчас."}
            }else if w.invited {
                span{class:"caption25","Сверьте адрес с другом по другому доверенному каналу. При несовпадении нажмите «Назад». Затем на экране входа вставьте тот же код приглашения. Автоматический вход будет пропущен."}
            }else{
                span{class:"caption25","Открыть этот сервер? Vorkiri загрузит его настройки и попробует восстановить сохранённый вход. Доступность сервера ещё не проверена."}
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use blitz_dom::{
        Document,
        input_editing::input_events::{
            BlitzKeyEvent, BlitzMouseButtonEvent, KeyState, MouseEventButton, MouseEventButtons, UiEvent,
        },
    };
    use dioxus_native::{DioxusDocument, prelude::dioxus_core::VirtualDom};

    fn refresh(doc: &mut DioxusDocument) {
        for _ in 0..15 {
            if !doc.poll(None) {
                break;
            }
        }
        doc.inner.resolve(0.);
        assert!(doc.inner.query_selector("input[type=password]").unwrap().is_none());
    }
    fn open(size: (u32, u32)) -> DioxusDocument {
        build(size, VirtualDom::new(FirstRun))
    }
    fn build(size: (u32, u32), dom: VirtualDom) -> DioxusDocument {
        crate::ui::register_fonts();
        let mut doc = DioxusDocument::new(dom, Default::default());
        let mut vp = doc.inner.get_viewport();
        vp.window_size = size;
        doc.inner.set_viewport(vp);
        doc.inner.add_user_agent_stylesheet(if size.0 == 900 {
            ":root{font-size:18px;}"
        } else {
            ":root{font-size:16px;}"
        });
        doc.initial_build();
        refresh(&mut doc);
        doc
    }
    fn paste(doc: &mut DioxusDocument, selector: &str, text: &str) {
        use blitz_dom::input_editing::input_shell::{ClipboardError, ShellProvider};
        struct Text(String);
        impl ShellProvider for Text {
            fn get_clipboard_text(&self) -> Result<String, ClipboardError> {
                Ok(self.0.clone())
            }
        }
        if matches!(selector, "#profile-pin" | "#invite-field" | "#import-pass") {
            TEST_CLIP.with(|c| *c.borrow_mut() = Some(text.to_owned()));
        }
        doc.inner.set_shell_provider(std::sync::Arc::new(Text(text.to_owned())));
        let id = doc.inner.query_selector(selector).unwrap().unwrap();
        doc.inner.set_focus_to(id);
        doc.handle_ui_event(UiEvent::KeyDown(BlitzKeyEvent {
            key: Key::Character("v".into()),
            code: Code::KeyV,
            modifiers: Modifiers::CONTROL,
            location: Location::Standard,
            is_auto_repeating: false,
            is_composing: false,
            state: KeyState::Pressed,
            text: None,
        }));
        refresh(doc);
    }
    fn report_screen(size: (u32, u32), facts: &'static str) -> DioxusDocument {
        fn seeded(facts: &'static str) -> Element {
            let wizard = use_signal(|| {
                let line = format!("VK1 ubuntu 24.04 x86_64 0 root 2233 1 {facts}");
                let info = crate::provision::fixture_report(&line).unwrap();
                Wizard {
                    host: info.flow.target().host.clone(),
                    port: info.flow.target().port.to_string(),
                    page: Page::Report,
                    report: Some(info),
                    ..Wizard::new()
                }
            });
            screen(wizard)
        }
        build(size, VirtualDom::new_with_props(seeded, facts))
    }
    fn visible_text(doc: &DioxusDocument, selector: &str) -> String {
        pos(doc, selector);
        let id = doc.inner.query_selector(selector).unwrap().unwrap();
        doc.inner.get_node(id).unwrap().text_content()
    }
    const LITE_NAME: &str = "Облегчённый (Lite)";
    const LITE_LIMITS: &str = "PostgreSQL 160 · API 120 · LiveKit 168 · шлюз 32";
    fn verify_preview(doc: &mut DioxusDocument, name: &str, reason: &str, budget: &str, limits: &str) {
        assert!(visible_text(doc, "#check-result").contains("проверка пройдена"));
        assert!(visible_text(doc, "#docker-status").contains("Docker и Compose доступны"));
        assert!(visible_text(doc, "#plan-profile").contains(name));
        assert!(doc.inner.query_selector("#ram-warning").unwrap().is_none());
        click(doc, "#setup-next");
        pos(doc, "#install-plan");
        assert!(visible_text(doc, "#plan-profile").contains(name));
        assert!(visible_text(doc, "#plan-reason").contains(reason));
        assert!(visible_text(doc, "#plan-budget").contains(budget));
        assert!(visible_text(doc, "#plan-limits").contains(limits));
        for absent in ["#plan-blocked", "#setup-next", "#check-vps"] {
            assert!(doc.inner.query_selector(absent).unwrap().is_none());
        }
        click(doc, "#setup-back");
        assert!(visible_text(doc, "#plan-profile").contains(name));
        click(doc, "#setup-back");
        pos(doc, "#host-pin");
        assert!(doc.inner.query_selector("#plan-profile").unwrap().is_none());
        assert!(doc.inner.query_selector("#check-result").unwrap().is_none());
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server29_synthetic_reports_never_authorize_install() {
        for facts in ["961 600 6505 0 0 ready", "961 600 6505 0 0 absent"] {
            let mut doc = report_screen((900, 560), facts);
            if facts.ends_with("absent") {
                assert!(visible_text(&doc, "#docker-status").contains("Docker не установлен"));
            }
            click(&mut doc, "#setup-next");
            pos(&doc, "#install-plan");
            let text = visible_text(&doc, "#setup-pane");
            assert!(text.contains("Docker Hub") && text.contains("Debian"));
            for change in
                ["/opt/vorkiri", "18443 TCP", "7881 TCP", "7882 UDP", "ежедневное", "тома", "Windows", "nginx"]
            {
                assert!(text.contains(change));
            }
            for id in ["#install-vps", "#confirm-install", "#docker-consent", "#root-reminder"] {
                assert!(doc.inner.query_selector(id).unwrap().is_none());
            }
            let line = format!("VK1 ubuntu 24.04 x86_64 0 root 2233 1 {facts}");
            let info = crate::provision::fixture_report(&line).unwrap();
            let mut w = Wizard {
                page: Page::Report,
                name: "Fixture".into(),
                host: info.flow.target().host.clone(),
                port: info.flow.target().port.to_string(),
                report: Some(info),
                ..Wizard::new()
            };
            w.advance().unwrap();
            w.confirm_install = true;
            w.docker_consent = true;
            let ticket = w.ticket.clone();
            assert!(w.take_install(&ticket).is_none());
            w.back();
            assert!(!w.confirm_install && !w.docker_consent);
            w.advance().unwrap();
            assert!(!std::rc::Rc::ptr_eq(&ticket, &w.ticket));
            assert!(w.take_install(&ticket).is_none());
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server25_native_profile_preview() {
        for size in [(900, 560), (1280, 800)] {
            for (facts, name, reason, budget, limits) in [
                ("961 600 6505 0 0 ready", LITE_NAME, "961 МиБ ОЗУ меньше", "480 МиБ", LITE_LIMITS),
                ("2048 600 4096 0 0 ready", LITE_NAME, "Доступно 600 МиБ", "480 МиБ", LITE_LIMITS),
                (
                    "1408 1216 4096 0 0 ready",
                    "Стандартный (Standard)",
                    "1408 МиБ ОЗУ достаточно",
                    "1152 МиБ",
                    "PostgreSQL 384 · API 320 · LiveKit 320 · шлюз 128",
                ),
            ] {
                let mut doc = report_screen(size, facts);
                verify_preview(&mut doc, name, reason, budget, limits);
            }
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server25_blocked_preview_has_no_profile() {
        for (facts, warning) in [
            ("895 600 6505 0 0 ready", Some(("#ram-warning", "896 МиБ"))),
            ("961 543 6505 0 0 ready", Some(("#ram-warning", "544 МиБ"))),
            ("2048 543 6505 0 0 ready", Some(("#ram-warning", "544 МиБ"))),
            ("961 600 4095 0 0 ready", Some(("#disk-warning", "4096 МиБ"))),
            ("961 600 6505 0 1 ready", None),
            ("1408 600 6505 1 0 ready", None),
        ] {
            let mut doc = report_screen((900, 560), facts);
            assert!(visible_text(&doc, "#check-result").contains("заблокирована"));
            if let Some((selector, text)) = warning {
                assert!(visible_text(&doc, selector).contains(text), "{facts}");
            }
            assert!(doc.inner.query_selector("#plan-profile").unwrap().is_none());
            click(&mut doc, "#setup-next");
            pos(&doc, "#plan-blocked");
            for absent in ["#plan-profile", "#plan-budget", "#setup-next", "#check-vps"] {
                assert!(doc.inner.query_selector(absent).unwrap().is_none());
            }
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server25_trust_is_not_success() {
        for size in [(900, 560), (1280, 800)] {
            let mut doc = open(size);
            click(&mut doc, "#create-server");
            paste(&mut doc, "#vps-name", "Сервер для встреч с друзьями");
            paste(&mut doc, "#vps-host", "vps.example.org");
            click(&mut doc, "#sudo-key");
            click(&mut doc, "#setup-next");
            pos(&doc, "#setup-error");
            paste(&mut doc, "#sudo-name", "alex");
            click(&mut doc, "#setup-next");
            pos(&doc, "#host-pin");
            click(&mut doc, "#setup-next");
            pos(&doc, "#setup-error");
            paste(&mut doc, "#host-pin", &format!("SHA256:{}", STANDARD_NO_PAD.encode([7; 32])));
            click(&mut doc, "#setup-next");
            pos(&doc, "#host-pending");
            pos(&doc, "#check-vps");
            assert!(doc.inner.query_selector("#setup-next").unwrap().is_none());
            click(&mut doc, "#setup-back");
            click(&mut doc, "#setup-back");
            pos(&doc, "#sudo-name");
            click(&mut doc, "#setup-next");
            pos(&doc, "#host-pin");
            click(&mut doc, "#setup-next");
            pos(&doc, "#setup-error");
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server32_explicit_host_preview_before_login() {
        let mut doc = open((900, 560));
        click(&mut doc, "#create-server");
        pos(&doc, "#vps-login");
        assert_eq!(visible_text(&doc, "#setup-next"), "Получить отпечаток");
        paste(&mut doc, "#vps-host", "127.0.0.1");
        assert!(doc.inner.query_selector("#check-vps").unwrap().is_none());
        click(&mut doc, "#root-key");
        click(&mut doc, "#setup-next");
        pos(&doc, "#host-pin");
        click(&mut doc, "#setup-back");
        click(&mut doc, "#root-pass");
        assert_eq!(visible_text(&doc, "#setup-next"), "Получить отпечаток");
    }
    #[test]
    fn server32_provider_defaults_and_login() {
        let mut w = Wizard { page: Page::Details, host: "192.0.2.31".into(), ..Wizard::new() };
        assert_eq!(w.port, "22");
        assert!(w.method == Login::Password);
        assert_eq!(w.target().unwrap().user, "root");
        assert_eq!(w.target().unwrap().method, Method::Password);
        for bad in ["", "-o", "a b", "a@b", "bad\n"] {
            w.user = bad.into();
            assert!(w.target().is_err());
        }
        w.user = "ubuntu".into();
        assert_eq!(w.target().unwrap().user, "ubuntu");
    }
    #[test]
    fn server25_validation_and_reset() {
        let mut f = Wizard::new();
        f.page = Page::Details;
        f.name = "Room#".into();
        f.host = "test.example.org".into();
        assert!(f.advance().is_err());
        f.name = "Room".into();
        for bad in ["0", "65536", "+22", "-1", ""] {
            f.port = bad.into();
            assert!(f.advance().is_err());
        }
        f.port = "22".into();
        for bad in ["-o", "a b", "user@server", "https://server", "example.org/path"] {
            f.host = bad.into();
            assert!(f.advance().is_err());
        }
        f.host = "host.example".into();
        f.advance().unwrap();
        f.fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode([9; 32]));
        f.advance().unwrap();
        assert_eq!(f.pending.as_ref().unwrap().phase(), sivryn_client_core::provision::Phase::VerifyingHost);
        f.back();
        assert!(f.pending.is_none() && f.fingerprint.is_empty());
        f.back();
        assert_eq!(f.name, "Room");
        f.back();
        assert!(f.host.is_empty());
    }
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "tools/test_profiles.py: disposable APPDATA, no application mount"]
    async fn server25_profile_confirmation() {
        let pin = std::env::var("VK_FIXTURE_PIN").unwrap();
        assert!(server_profile::id().is_none());
        assert!(std::env::var_os("VORKIRI_SERVER").is_none());
        let mut doc = open((900, 560));
        click(&mut doc, "#existing-server");
        paste(&mut doc, "#profile-pin", &pin);
        click(&mut doc, "#setup-next");
        pos(&doc, "#profile-address");
        assert!(server_profile::id().is_none());
        click(&mut doc, "#setup-back");
        click(&mut doc, "#setup-next");
        pos(&doc, "#profile-address");
        drop(doc);
        let mut owner = Wizard { page: Page::Installed, receipt: Some(sample_receipt(pin.clone())), ..Wizard::new() };
        owner.advance().unwrap();
        assert!(owner.page == Page::Review && owner.invited && !owner.endpoint.is_empty());
        owner.back();
        assert!(owner.page == Page::Installed && owner.receipt.is_some());
        owner.advance().unwrap();
        assert!(server_profile::id().is_none());
        // Same production transition, without launching tray/audio or reading real credentials.
        let mut wizard = Wizard::new();
        wizard.page = Page::Select;
        wizard.pin = pin.clone();
        wizard.advance().unwrap();
        assert!(server_profile::id().is_none());
        wizard.advance().unwrap();
        assert!(wizard.page == Page::Open);
        assert_eq!(server_profile::id(), Some(pin.as_str()));
    }
    #[test]
    fn server25_invite_skips_restore_without_forgetting_account() {
        fn with_account() -> crate::settings::Settings {
            crate::settings::Settings {
                auto_login: Some(crate::store::AccountId {
                    instance: "https://chat.example.org".into(),
                    user_id: super::super::UserId::new(),
                }),
                ..Default::default()
            }
        }
        fn probe(invited: bool) -> Element {
            if invited {
                provide_context(InviteEntry(true));
            }
            let state = super::super::use_initial_state(with_account);
            assert_eq!(*state.restoring.peek(), !invited);
            assert!(state.settings.peek().auto_login.is_some());
            rsx! {div{}}
        }
        for invited in [false, true] {
            let mut dom = VirtualDom::new_with_props(probe, invited);
            dom.rebuild_in_place();
        }
    }
    #[test]
    fn server25_cancel_clears_attempt_and_forbids_reentry() {
        let mut f = Wizard::new();
        f.name = "Проверка".into();
        f.host = "vps.example".into();
        f.page = Page::Details;
        f.advance().unwrap();
        f.fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode([9; 32]));
        f.advance().unwrap();
        let (_, _, mut rx) = f.dispatch().unwrap();
        assert!(f.dispatch().is_none());
        f.back();
        assert!(matches!(rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Closed)));
        assert!(f.page == Page::Trust && f.pending.is_none() && f.fingerprint.is_empty());
        f.back();
        f.method = Login::Password;
        f.advance().unwrap();
        f.fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode([9; 32]));
        f.advance().unwrap();
        let (flow, _, _) = f.dispatch().unwrap();
        assert_eq!(flow.target().method, Method::Password);
        assert!(f.dispatch().is_none());
    }
    async fn live_check(host: &str, port: &str, pin: &str) -> DioxusDocument {
        fn seeded(props: (String, String)) -> Element {
            let state = use_signal(|| Wizard {
                host: props.0,
                port: props.1,
                name: "Проверка VPS".into(),
                page: Page::Details,
                method: Login::RootKey,
                ..Wizard::new()
            });
            screen(state)
        }
        let mut doc = build((900, 560), VirtualDom::new_with_props(seeded, (host.to_owned(), port.to_owned())));
        click(&mut doc, "#setup-next");
        paste(&mut doc, "#host-pin", pin);
        click(&mut doc, "#setup-next");
        click(&mut doc, "#check-vps");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(26);
        while doc.inner.query_selector("#vps-busy").unwrap().is_some() {
            assert!(tokio::time::Instant::now() < deadline, "UI timeout");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            refresh(&mut doc);
        }
        doc
    }
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "Writes to one authorized temporary VPS and publishes three ports. Never run as a suite."]
    async fn server29_live_install() {
        use std::{io::Read, time::Duration};
        assert!(std::env::var("VK_AUTHORIZED_INSTALL").as_deref() == Ok("temporary-three-ports"));
        let mut line = String::new();
        std::io::stdin().take(513).read_to_string(&mut line).unwrap();
        assert!(line.len() <= 512);
        let parts: Vec<_> = line.split_ascii_whitespace().collect();
        let [host, port, pin] = parts.as_slice() else { panic!("expected IP, port and host fingerprint") };
        assert!(host.parse::<std::net::Ipv4Addr>().is_ok());
        assert!(port.parse::<u16>().is_ok_and(|p| p != 0));
        assert!(pin.strip_prefix("SHA256:").is_some_and(|s| STANDARD_NO_PAD.decode(s).is_ok_and(|v| v.len() == 32)));
        let mut doc = live_check(host, port, pin).await;
        pos(&doc, "#check-result");
        assert!(doc.inner.query_selector("#install-vps").unwrap().is_none());
        click(&mut doc, "#setup-next");
        pos(&doc, "#install-plan");
        let pane = doc.inner.query_selector("#setup-pane").unwrap().unwrap();
        doc.inner.scroll_node_by(pane, 0., -2000.);
        refresh(&mut doc);
        assert!(doc.inner.query_selector("#root-reminder").unwrap().is_none());
        if doc.inner.query_selector("#docker-consent").unwrap().is_some() {
            click(&mut doc, "#docker-consent");
        }
        click(&mut doc, "#confirm-install");
        click(&mut doc, "#install-vps");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
        while doc.inner.query_selector("#copy-friend").unwrap().is_none() {
            if let Some(id) = doc.inner.query_selector("#setup-error").unwrap() {
                panic!("setup status: {}", doc.inner.get_node(id).unwrap().text_content());
            }
            assert!(doc.inner.query_selector("#install-busy").unwrap().is_some(), "installation did not complete");
            assert!(tokio::time::Instant::now() < deadline, "installation UI timeout");
            tokio::time::sleep(Duration::from_millis(100)).await;
            refresh(&mut doc);
        }
        for id in ["#copy-owner", "#copy-friend", "#enter-owner"] {
            pos(&doc, id);
        }
        assert!(doc.inner.query_selector("#setup-error").unwrap().is_none());
        assert!(doc.inner.query_selector("#install-vps").unwrap().is_none());
        println!("INSTALL_UI_OK");
    }
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "Explicitly authorized low-memory VPS only. One target and trusted pin via stdin."]
    async fn server25_live_readonly() {
        use std::io::Read;
        assert!(std::env::var("VK_AUTHORIZED_PREFLIGHT").as_deref() == Ok("one-read-only-test"));
        let mut line = String::new();
        std::io::stdin().take(512).read_to_string(&mut line).unwrap();
        let parts: Vec<_> = line.split_ascii_whitespace().collect();
        let [host, port, pin, mode] = parts.as_slice() else { panic!("missing test parameters") };
        let _: std::net::IpAddr = host.parse().unwrap();
        let _: u16 = port.parse().unwrap();
        assert!(matches!(*mode, "mismatch" | "live" | "lite"));
        let mut doc = live_check(host, port, pin).await;
        if let Some(id) = doc.inner.query_selector("#setup-error").unwrap() {
            let message = doc.inner.get_node(id).unwrap().text_content();
            if message.contains("Отпечаток хоста не совпадает") && *mode == "mismatch" {
                assert!(doc.inner.query_selector("#check-result").unwrap().is_none());
                println!("READONLY_UI_MISMATCH_REFUSED");
                return;
            }
            panic!("setup status: {message}");
        }
        if *mode == "lite" {
            verify_preview(&mut doc, LITE_NAME, "меньше порога Standard", "480 МиБ", LITE_LIMITS);
            println!("READONLY_UI_VERIFIED DOCKER_READY LITE_PREVIEW 480_MIB BACK_OK");
            return;
        }
        assert!(*mode == "live");
        if doc.inner.query_selector("#plan-profile").unwrap().is_some() {
            assert!(visible_text(&doc, "#docker-status").contains("Docker не установлен"));
            click(&mut doc, "#setup-next");
            assert!(doc.inner.query_selector("#docker-consent").unwrap().is_some());
            pos(&doc, "#install-vps");
            click(&mut doc, "#setup-back");
            click(&mut doc, "#setup-back");
            pos(&doc, "#host-pin");
            println!("READONLY_UI_VERIFIED DOCKER_ABSENT CONSENT_REQUIRED BACK_OK");
            return;
        }
        for (selector, expected) in [
            ("#check-result", "Установка заблокирована"),
            ("#docker-status", "Docker не установлен"),
            ("#ram-warning", "Мало памяти"),
        ] {
            pos(&doc, selector);
            let id = doc.inner.query_selector(selector).unwrap().unwrap();
            assert!(doc.inner.get_node(id).unwrap().text_content().contains(expected));
        }
        click(&mut doc, "#setup-next");
        pos(&doc, "#install-plan");
        pos(&doc, "#plan-blocked");
        assert!(doc.inner.query_selector("#setup-next").unwrap().is_none());
        click(&mut doc, "#setup-back");
        pos(&doc, "#check-result");
        click(&mut doc, "#setup-back");
        pos(&doc, "#host-pin");
        assert!(doc.inner.query_selector("#check-result").unwrap().is_none());
        println!("READONLY_UI_VERIFIED DOCKER_ABSENT RAM_WARNING PLAN_BLOCKED BACK_OK");
    }
    fn pos(doc: &DioxusDocument, sel: &str) -> (f32, f32) {
        let id = doc.inner.query_selector(sel).unwrap().unwrap_or_else(|| panic!("missing {sel}"));
        let node = doc.inner.get_node(id).unwrap();
        let p = node.absolute_position(0., 0.);
        let s = node.final_layout.size;
        let (w, h) = doc.inner.get_viewport().window_size;
        assert!(
            p.x >= 0.
                && p.y >= 0.
                && s.width > 1.
                && s.height > 1.
                && p.x + s.width <= w as f32 + 1.
                && p.y + s.height <= h as f32 + 1.,
            "{sel} {:?}",
            (p.x, p.y, s.width, s.height)
        );
        (p.x + s.width / 2., p.y + s.height / 2.)
    }
    fn click(doc: &mut DioxusDocument, sel: &str) {
        let (x, y) = pos(doc, sel);
        let event = |held| BlitzMouseButtonEvent {
            x,
            y,
            button: MouseEventButton::Main,
            buttons: if held { MouseEventButtons::Primary } else { MouseEventButtons::empty() },
            mods: Modifiers::empty(),
        };
        for e in [UiEvent::MouseMove(event(false)), UiEvent::MouseDown(event(true)), UiEvent::MouseUp(event(false))] {
            doc.handle_ui_event(e);
            refresh(doc);
        }
    }
    fn key(doc: &mut DioxusDocument, selector: &str, key: Key, code: Code) {
        let id = doc.inner.query_selector(selector).unwrap().unwrap();
        doc.inner.set_focus_to(id);
        doc.handle_ui_event(UiEvent::KeyDown(BlitzKeyEvent {
            key,
            code,
            modifiers: Modifiers::empty(),
            location: Location::Standard,
            is_auto_repeating: false,
            is_composing: false,
            state: KeyState::Pressed,
            text: None,
        }));
        refresh(doc);
    }
    fn sample_receipt(pin: String) -> Receipt {
        Receipt { pin, owner: "fixture-owner-only".into(), friend: "fixture-friend-only".into() }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server32_optional_password_offer_after_success_only() {
        fn seeded(mode: u8) -> Element {
            let state = use_signal(|| {
                let mut w = Wizard { page: Page::Installing, root_reminder: mode != 1, ..Wizard::new() };
                if mode == 2 {
                    w.method = Login::RootKey;
                }
                if mode == 3 {
                    w.user = "ubuntu".into();
                }
                let ticket = w.ticket.clone();
                w.finish_install(&ticket, if mode == 4 { Err("test") } else { Ok(sample_receipt("invalid".into())) });
                w
            });
            screen(state)
        }
        for mode in 1..=4 {
            let doc = build((760, 540), VirtualDom::new_with_props(seeded, mode));
            assert!(doc.inner.query_selector("#root-guidance").unwrap().is_none());
        }
        for size in [(504, 391), (760, 540), (900, 560), (1280, 800)] {
            let mut doc = build(size, VirtualDom::new_with_props(seeded, 0));
            assert!(visible_text(&doc, "#root-guidance").contains("Сменить"));
            assert!(doc.inner.query_selector("#root-steps").unwrap().is_none());
            click(&mut doc, "#root-how");
            // Short windows scroll inside the setup pane. Check both ends of the guidance.
            let pane = doc.inner.query_selector("#setup-pane").unwrap().unwrap();
            let steps = doc.inner.query_selector("#root-steps").unwrap().unwrap();
            let node = doc.inner.get_node(steps).unwrap();
            let help = node.text_content();
            let top = node.absolute_position(0., 0.).y;
            assert!(top > 0. && top < pos(&doc, ".foot25").1 && node.final_layout.scroll_width() <= 1.);
            let height = node.final_layout.size.height;
            doc.inner.scroll_node_by(pane, 0., -2000.);
            refresh(&mut doc);
            let footer = doc.inner.query_selector(".foot25").unwrap().unwrap();
            assert!(
                doc.inner.get_node(steps).unwrap().absolute_position(0., 0.).y + height
                    <= doc.inner.get_node(footer).unwrap().absolute_position(0., 0.).y
            );
            doc.inner.scroll_node_by(pane, 0., 2000.);
            refresh(&mut doc);
            for hint in ["passwd", "не закрывайте", "без ключа", "другие программы"]
            {
                assert!(help.contains(hint), "{hint}");
            }
            assert!(doc.inner.query_selector("input").unwrap().is_none());
            click(&mut doc, "#root-later");
            assert!(doc.inner.query_selector("#root-guidance").unwrap().is_none());
            pos(&doc, "#copy-owner");
            pos(&doc, "#copy-friend");
            pos(&doc, "#enter-owner");
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server29_native_receipt_and_invite_privacy() {
        fn seeded() -> Element {
            let state = use_signal(|| {
                let mut w =
                    Wizard { page: Page::Installing, method: Login::Password, root_reminder: true, ..Wizard::new() };
                w.back();
                let ticket = w.ticket.clone();
                w.finish_install(&Rc::new(()), Err("stale"));
                w.finish_install(&ticket, Ok(sample_receipt("invalid".into())));
                w.finish_install(&ticket, Err("duplicate"));
                w
            });
            screen(state)
        }
        for size in [(900, 560), (760, 540), (1280, 800)] {
            TEST_CLIP.with(|c| *c.borrow_mut() = None);
            let mut doc = build(size, VirtualDom::new(seeded));
            assert!(doc.inner.query_selector("#setup-back").unwrap().is_none());
            assert!(doc.inner.query_selector("#root-guidance").unwrap().is_some());
            key(&mut doc, "#copy-owner", Key::Escape, Code::Escape);
            assert!(TEST_CLIP.with(|c| c.borrow().is_none()));
            for (id, value) in [("#copy-owner", "fixture-owner-only"), ("#copy-friend", "fixture-friend-only")] {
                click(&mut doc, id);
                assert!(TEST_CLIP.with(|c| c.borrow().as_deref() == Some(value)));
                assert!(!visible_text(&doc, ".box25").contains("fixture-"));
            }
            click(&mut doc, "#enter-owner");
            pos(&doc, "#setup-error");
            click(&mut doc, "#copy-owner");
            pos(&doc, "#copy-friend");
            drop(doc);
            let mut doc = open(size);
            click(&mut doc, "#join-invite");
            click(&mut doc, "#import-pass");
            pos(&doc, "#setup-error");
            click(&mut doc, "#toggle-local");
            pos(&doc, "#profile-pin");
            assert!(!visible_text(&doc, ".box25").contains("fixture-"));
            assert!(TEST_CLIP.with(|c| c.borrow().as_deref() == Some("fixture-owner-only")));
            // Accidental paste in the public-pin field must not leave the pass in the editor.
            paste(&mut doc, "#profile-pin", "VK3.fixture-private");
            let id = doc.inner.query_selector("#profile-pin").unwrap().unwrap();
            let input = doc.inner.get_node(id).unwrap();
            assert!(input.element_data().unwrap().text_input_data().unwrap().editor.raw_text().is_empty());
            click(&mut doc, "#setup-back");
            click(&mut doc, "#existing-server");
            assert!(doc.inner.query_selector("#import-pass").unwrap().is_none());
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server29_password_external_only() {
        fn seeded() -> Element {
            let state = use_signal(|| {
                let mut w = Wizard { host: "192.0.2.31".into(), page: Page::Details, ..Wizard::new() };
                let (t, ticket, _rx) = w.begin_preview().unwrap();
                w.finish_preview(&ticket, t, Ok(("192.0.2.31".parse().unwrap(), [7; 32])));
                w
            });
            screen(state)
        }
        for size in [(504, 391), (760, 540), (900, 560), (1280, 800)] {
            let mut doc = build(size, VirtualDom::new(seeded));
            assert_eq!(visible_text(&doc, "#host-digest"), format!("SHA256:{}", STANDARD_NO_PAD.encode([7; 32])));
            let node = doc.inner.get_node(doc.inner.query_selector("#host-digest").unwrap().unwrap()).unwrap();
            assert!(node.final_layout.scroll_width() <= 1., "digest clipped at {size:?}");
            pos(&doc, "#check-vps");
            assert!(visible_text(&doc, ".box25").contains("Windows OpenSSH"));
            assert!(doc.inner.query_selector("#root-reminder").unwrap().is_none());
            assert!(doc.inner.query_selector("input").unwrap().is_none());
            click(&mut doc, "#check-vps");
            pos(&doc, "#host-digest");
            if size.0 > 504 {
                click(&mut doc, "#confirm-host");
                pos(&doc, "#confirm-host[aria-checked=true]");
                click(&mut doc, "#confirm-host");
                pos(&doc, "#confirm-host[aria-checked=false]");
            }
            click(&mut doc, "#setup-back");
            pos(&doc, "#vps-host");
            assert!(doc.inner.query_selector("#host-digest").unwrap().is_none());
        }
    }
    #[test]
    fn server32_cancel_edit_and_key_change_block_login() {
        let mut w = Wizard { page: Page::Details, host: "192.0.2.31".into(), ..Wizard::new() };
        let ip = w.host.parse().unwrap();
        let (old, stale, mut rx) = w.begin_preview().unwrap();
        assert!(w.begin_preview().is_err() && w.dispatch().is_none());
        w.back();
        assert!(matches!(rx.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Closed)));
        let (target, ticket, _rx) = w.begin_preview().unwrap();
        w.finish_preview(&stale, old, Ok((ip, [1; 32])));
        assert!(w.page == Page::Fetching && w.preview.is_none());
        w.finish_preview(&ticket, target, Ok((ip, [2; 32])));
        assert!(w.dispatch().is_none());
        w.preview.as_mut().unwrap().confirmed = true;
        w.port = "2222".into();
        assert!(w.dispatch().is_none());
        w.port = "22".into();
        let (mut flow, id, _cancel) = w.dispatch().unwrap();
        assert!(w.dispatch().is_none());
        assert!(flow.verify_host(&id, [3; 32]).is_err());
        w.back();
        assert!(w.page == Page::Details && w.preview.is_none() && w.report.is_none());
        let (t, ticket, _rx) = w.begin_preview().unwrap();
        w.finish_preview(&ticket, t, Err("Нет ответа"));
        assert!(w.page == Page::Details && w.error.is_some() && w.preview.is_none());
    }
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "requires a private desktop and an independently pinned disposable loopback VPS"]
    async fn server32_password_loopback() {
        assert_eq!(std::env::var("VK_AUTHORIZED_PREFLIGHT").as_deref(), Ok("one-read-only-loopback"));
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        let (port, pin) = line.trim().split_once(' ').unwrap();
        let port = port.parse::<u16>().unwrap();
        assert!(port >= 1024 && pin.starts_with("SHA256:") && pin.len() == 50);
        fn seeded(port: u16) -> Element {
            let state = use_signal(|| Wizard { page: Page::Details, port: port.to_string(), ..Wizard::new() });
            screen(state)
        }
        let mut doc = build((900, 560), VirtualDom::new_with_props(seeded, port));
        paste(&mut doc, "#vps-host", "127.0.0.1");
        click(&mut doc, "#setup-next");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(50);
        for busy in ["#fetching-host", "#vps-busy"] {
            while doc.inner.query_selector(busy).unwrap().is_some() {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                refresh(&mut doc);
            }
            if doc.inner.query_selector("#setup-error").unwrap().is_some() {
                panic!("{}", visible_text(&doc, "#setup-error"));
            }
            if busy == "#fetching-host" {
                assert!(visible_text(&doc, "#host-digest") == pin);
                assert!(doc.inner.query_selector("input").unwrap().is_none());
                click(&mut doc, "#confirm-host");
                click(&mut doc, "#check-vps");
                pos(&doc, "#vps-busy");
            }
        }
        assert!(visible_text(&doc, "#check-result").contains("проверка пройдена"));
        pos(&doc, "#plan-profile");
        click(&mut doc, "#setup-next");
        pos(&doc, "#install-plan");
        let pane = doc.inner.query_selector("#setup-pane").unwrap().unwrap();
        doc.inner.scroll_node_by(pane, 0., -2000.);
        refresh(&mut doc);
        pos(&doc, "#root-reminder[aria-checked=true]");
        click(&mut doc, "#root-reminder");
        pos(&doc, "#root-reminder[aria-checked=false]");
        pos(&doc, "#confirm-install[aria-checked=false]");
        click(&mut doc, "#setup-back");
        click(&mut doc, "#setup-back");
        pos(&doc, "#vps-login");
        println!("LOOPBACK_PASSWORD_UI_PIN_OK READONLY_REPORT_PLAN_BACK_OK");
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server29_native_busy_and_failure() {
        fn seeded() -> Element {
            let state = use_signal(|| Wizard { page: Page::Installing, ..Wizard::new() });
            screen(state)
        }
        let mut doc = build((900, 560), VirtualDom::new(seeded));
        key(&mut doc, "#install-busy", Key::Escape, Code::Escape);
        pos(&doc, "#install-busy");
        for id in ["#setup-home", "#setup-back", "#install-vps", "#setup-next", "#copy-owner"] {
            assert!(doc.inner.query_selector(id).unwrap().is_none());
        }
        let mut w = Wizard { page: Page::Installing, ..Wizard::new() };
        let ticket = w.ticket.clone();
        assert!(w.take_install(&ticket).is_none());
        w.finish_install(&ticket, Err("controlled failure"));
        assert!(w.page == Page::Failed && w.error == Some("controlled failure"));
        w.back();
        assert!(w.page == Page::Details && w.report.is_none() && w.error.is_none());
    }
    #[tokio::test(flavor = "current_thread")]
    async fn guest27_invitation_first_and_local_disclosure() {
        for size in [(760, 540), (900, 560), (1280, 800)] {
            let mut doc = open(size);
            click(&mut doc, "#join-invite");
            assert!(doc.inner.query_selector("#profile-pin").unwrap().is_none());
            assert!(!visible_text(&doc, ".box25").contains("SHA-256"));
            assert_eq!(visible_text(&doc, "#setup-next"), "Продолжить");
            click(&mut doc, "#setup-next");
            pos(&doc, "#setup-error");
            paste(&mut doc, "#invite-field", "VK3.fixture-private");
            pos(&doc, "#setup-error");
            assert!(!visible_text(&doc, ".box25").contains("fixture-private"));
            click(&mut doc, "#toggle-local");
            pos(&doc, "#profile-pin");
            assert!(doc.inner.query_selector("#import-pass").unwrap().is_none());
            click(&mut doc, "#toggle-local");
            pos(&doc, "#import-pass");
            assert!(doc.inner.query_selector("#profile-pin").unwrap().is_none());
            assert!(doc.inner.query_selector("#setup-error").unwrap().is_none());
            click(&mut doc, "#setup-back");
            pos(&doc, "#join-invite");
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn edition27_client_explains_owner_package_before_ssh() {
        fn seeded(owner: bool) -> Element {
            let state = use_signal(|| Wizard { has_package: owner, ..Wizard::new() });
            screen(state)
        }
        let mut owner = build((900, 560), VirtualDom::new_with_props(seeded, true));
        assert!(!visible_text(&owner, "#create-server").contains("Owner"));
        click(&mut owner, "#create-server");
        pos(&owner, "#vps-host");
        assert!(owner.inner.query_selector("#package-note").unwrap().is_none());
        let mut doc = build((900, 560), VirtualDom::new_with_props(seeded, false));
        assert!(visible_text(&doc, "#create-server").contains("Owner"));
        click(&mut doc, "#create-server");
        assert!(visible_text(&doc, "#package-note").contains("только проверка"));
        pos(&doc, "#vps-host");
        assert!(doc.inner.query_selector("#install-vps").unwrap().is_none());
    }
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "tools/test_profiles.py: generated invitation on stdin, disposable profile only"]
    async fn guest27_public_profile_only_after_continue() {
        use std::io::Read;
        let mut code = String::new();
        std::io::stdin().take(16384).read_to_string(&mut code).unwrap();
        let pin = std::env::var("VK_FIXTURE_PIN").unwrap();
        assert!(pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()));
        let path = std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap())
            .join("VorkiriServers")
            .join(format!("{pin}.json"));
        assert!(!path.exists() && server_profile::id().is_none());
        let mut doc = open((900, 560));
        click(&mut doc, "#join-invite");
        paste(&mut doc, "#import-pass", &code);
        assert!(visible_text(&doc, "#invite-field").contains("Приглашение вставлено"));
        assert!(!visible_text(&doc, ".box25").contains("VK3."));
        assert!(doc.inner.query_selector("input").unwrap().is_none());
        paste(&mut doc, "#import-pass", "invalid");
        pos(&doc, "#setup-error");
        click(&mut doc, "#setup-next");
        assert!(!path.exists());
        TEST_CLIP.with(|c| *c.borrow_mut() = Some(code));
        click(&mut doc, "#import-pass");
        assert!(visible_text(&doc, "#invite-field").contains("Приглашение вставлено"));
        assert!(!path.exists());
        TEST_CLIP.with(|c| *c.borrow_mut() = None);
        click(&mut doc, "#setup-next");
        assert!(path.is_file() && server_profile::id().is_none());
        assert_eq!(visible_text(&doc, "#profile-address"), "https://192.0.2.1:18443");
        click(&mut doc, "#setup-back");
        assert!(!visible_text(&doc, "#invite-field").contains("Приглашение вставлено"));
        click(&mut doc, "#toggle-local");
        paste(&mut doc, "#profile-pin", &pin);
        click(&mut doc, "#setup-next");
        pos(&doc, "#profile-address");
        assert!(server_profile::id().is_none());
    }
    // Model the resize event returned by the OS, not a crop of the panel.
    fn fit_entry(doc: &mut DioxusDocument) -> (u32, u32) {
        for _ in 0..5 {
            let size = crate::window::entry_size(&doc.inner).unwrap();
            let mut viewport = doc.inner.get_viewport();
            if viewport.window_size == size {
                return size;
            }
            viewport.window_size = size;
            doc.inner.set_viewport(viewport);
            refresh(doc);
        }
        panic!("window size did not settle");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resize30_manual_drag_keeps_frame_and_controls_in_bounds() {
        fn resize(doc: &mut DioxusDocument, size: (u32, u32)) {
            let mut viewport = doc.inner.get_viewport();
            viewport.window_size = size;
            doc.inner.set_viewport(viewport);
            refresh(doc);
            let panel = doc.inner.get_node(doc.inner.query_selector(".box25").unwrap().unwrap()).unwrap();
            let p = panel.absolute_position(0., 0.);
            let s = panel.final_layout.size;
            let edges = [p.x, p.y, size.0 as f32 - p.x - s.width, size.1 as f32 - p.y - s.height];
            assert!(edges.into_iter().all(|e| (15.0..=17.0).contains(&e)), "{size:?}: {edges:?}");
        }
        let mut doc = open((652, 464));
        for size in [(1233, 736), (1390, 623), (760, 540), (652, 464)] {
            resize(&mut doc, size);
            let (x, y) = pos(&doc, "#join-invite");
            assert!((x * 2. - size.0 as f32).abs() <= 2. && y > size.1 as f32 * 0.7);
            click(&mut doc, "#join-invite");
            for size in [(1390, 623), (440, 340), (850, 560), (851, 560), (1920, 1080), size] {
                resize(&mut doc, size);
                let (x, y) = pos(&doc, "#setup-next");
                assert!(x > size.0 as f32 - 130. && y > size.1 as f32 - 65., "{size:?}: next at {x},{y}");
                pos(&doc, "#setup-back");
            }
            click(&mut doc, "#setup-back");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn compact29_whole_window_follows_each_route() {
        fn check(doc: &mut DioxusDocument, label: &str) -> (u32, u32) {
            let (w, h) = fit_entry(doc);
            let node = doc.inner.get_node(doc.inner.query_selector(".box25").unwrap().unwrap()).unwrap();
            let origin = node.absolute_position(0., 0.);
            let size = node.final_layout.size;
            let edges = [origin.x, origin.y, w as f32 - origin.x - size.width, h as f32 - origin.y - size.height];
            println!("{label}: {w}x{h}, edges {edges:?}");
            assert!(edges.into_iter().all(|edge| (12.0..=24.0).contains(&edge)), "{edges:?}");
            if let Some(id) = doc.inner.query_selector("#setup-pane").unwrap() {
                let pane = doc.inner.get_node(id).unwrap();
                assert!(pane.final_layout.scroll_height() <= 2., "clipped: {label}");
                pos(doc, "#setup-back");
                pos(doc, "#setup-next");
                pos(doc, "#setup-steps");
            }
            (w, h)
        }
        let mut doc = open((1280, 800));
        let home = check(&mut doc, "home");
        assert!(home.0 < 700 && home.1 < 480);
        for id in ["#existing-server", "#join-invite", "#create-server"] {
            click(&mut doc, id);
            let size = check(&mut doc, id);
            assert!(size.0 > home.0);
            if id == "#join-invite" {
                click(&mut doc, "#toggle-local");
                check(&mut doc, "local");
                pos(&doc, "#profile-pin");
                click(&mut doc, "#toggle-local");
                assert_eq!(check(&mut doc, id), size);
            } else if id == "#create-server" {
                click(&mut doc, "#sudo-key");
                assert!(check(&mut doc, "sudo").1 > size.1);
                pos(&doc, "#sudo-name");
                click(&mut doc, "#root-key");
                assert_eq!(check(&mut doc, id), size);
            }
            click(&mut doc, "#setup-back");
            assert_eq!(check(&mut doc, "home"), home);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn compact28_size_follows_content() {
        fn bounds(doc: &DioxusDocument, selector: &str) -> (f32, f32) {
            pos(doc, selector);
            let node = doc.inner.get_node(doc.inner.query_selector(selector).unwrap().unwrap()).unwrap();
            let y = node.absolute_position(0., 0.).y;
            (y, y + node.final_layout.size.height)
        }
        for size in [(1280, 800), (900, 560), (760, 540), (1600, 1000)] {
            let mut doc = open(size);
            fit_entry(&mut doc);
            let (top, bottom) = bounds(&doc, ".box25");
            let gap = bottom - bounds(&doc, "#join-invite").1;
            println!("{size:?} home h={} bottom-gap={gap}", bottom - top);
            assert!((12.0..=48.0).contains(&gap), "home gap {gap}");
            for (route, last) in [
                ("#join-invite", "#toggle-local"),
                ("#existing-server", "#profile-pin"),
                ("#create-server", "#sudo-key"),
            ] {
                click(&mut doc, route);
                let size = fit_entry(&mut doc);
                let (top, bottom) = bounds(&doc, ".box25");
                let (foot, end) = bounds(&doc, ".foot25");
                let gap = foot - bounds(&doc, last).1;
                println!("{size:?} {route} h={} gap={gap}", bottom - top);
                assert!(top >= 12. && bottom <= size.1 as f32 - 12. && (bottom - end).abs() <= 2.);
                if size.0 >= 900 {
                    assert!(pos(&doc, "#setup-steps").0 < pos(&doc, last).0);
                }
                let max_gap = match route {
                    "#join-invite" => 56.,
                    "#existing-server" => 108.,
                    _ => 94.,
                };
                assert!((0.0..=max_gap).contains(&gap), "{route} gap={gap}");
                assert!(bounds(&doc, "#setup-next").0 >= foot);
                if route == "#join-invite" {
                    click(&mut doc, "#toggle-local");
                    fit_entry(&mut doc);
                    assert!(bounds(&doc, "#profile-pin").1 <= bounds(&doc, ".foot25").0);
                    click(&mut doc, "#toggle-local");
                    fit_entry(&mut doc);
                    assert_eq!(bounds(&doc, ".box25"), (top, bottom));
                }
                if route == "#create-server" {
                    click(&mut doc, "#sudo-key");
                    let size = fit_entry(&mut doc);
                    assert!(bounds(&doc, ".foot25").1 <= size.1 as f32);
                    assert!(bounds(&doc, "#sudo-name").1 <= bounds(&doc, ".foot25").0);
                }
                click(&mut doc, "#setup-back");
            }
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn compact28_long_plan_scrolls_inside_fixed_controls() {
        let mut doc = report_screen((900, 560), "961 600 6505 0 0 absent");
        let report_top = pos(&doc, "#check-result").1;
        click(&mut doc, "#setup-next");
        let back = pos(&doc, "#setup-back");
        let steps = pos(&doc, "#setup-steps");
        let pane = doc.inner.query_selector("#setup-pane").unwrap().unwrap();
        pos(&doc, "#install-plan");
        let last = doc
            .inner
            .get_node(pane)
            .unwrap()
            .children
            .iter()
            .copied()
            .rev()
            .find(|&id| doc.inner.get_node(id).unwrap().is_element())
            .expect("last plan element");
        let top = doc.inner.get_node(last).unwrap().absolute_position(0., 0.).y;
        doc.inner.scroll_node_by(pane, 0., -2000.);
        refresh(&mut doc);
        let node = doc.inner.get_node(last).unwrap();
        let y = node.absolute_position(0., 0.).y;
        let footer = doc.inner.query_selector(".foot25").unwrap().unwrap();
        println!(
            "last plan element: top {top} -> {y}, bottom {}, footer {}",
            y + node.final_layout.size.height,
            doc.inner.get_node(footer).unwrap().absolute_position(0., 0.).y
        );
        assert!(
            y < top
                && y + node.final_layout.size.height <= doc.inner.get_node(footer).unwrap().absolute_position(0., 0.).y
        );
        assert_eq!(back, pos(&doc, "#setup-back"));
        assert_eq!(steps, pos(&doc, "#setup-steps"));
        click(&mut doc, "#setup-back");
        assert_eq!(pos(&doc, "#check-result").1, report_top, "plan scroll leaked into report");
        assert!(pos(&doc, "#check-result").1 > pos(&doc, ".bar25").1);
    }
    #[tokio::test(flavor = "current_thread")]
    async fn server25_native_first_run() {
        for size in [(900, 560), (1280, 800)] {
            let mut doc = open(size);
            pos(&doc, "#existing-server");
            click(&mut doc, "#create-server");
            assert!(pos(&doc, "#setup-steps").0 < pos(&doc, "#vps-host").0);
            for id in ["#vps-name", "#vps-port", "#root-pass", "#root-key", "#sudo-key", "#setup-next"] {
                pos(&doc, id);
            }
            click(&mut doc, "#setup-next");
            pos(&doc, "#setup-error");
            click(&mut doc, "#sudo-key");
            pos(&doc, "#sudo-name");
            click(&mut doc, "#root-key");
            assert!(doc.inner.query_selector("#sudo-name").unwrap().is_none());
            key(&mut doc, "#vps-host", Key::Escape, Code::Escape);
            click(&mut doc, "#join-invite");
            pos(&doc, "#invite-guide");
            pos(&doc, "#import-pass");
            click(&mut doc, "#toggle-local");
            pos(&doc, "#profile-pin");
            assert!(doc.inner.query_selector("#vps-host").unwrap().is_none());
            click(&mut doc, "#setup-back");
            click(&mut doc, "#existing-server");
            assert!(doc.inner.query_selector("#invite-guide").unwrap().is_none());
            pos(&doc, "#profile-pin");
            click(&mut doc, "#setup-next");
            pos(&doc, "#setup-error");
            click(&mut doc, "#setup-back");
            pos(&doc, "#create-server");
        }
    }
}
