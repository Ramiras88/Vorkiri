//! The icon in the notification area: the Vorkiri mark with the own status
//! (or, in a call, a green bubble that fills while you speak), a menu with
//! Open, Check for updates and Quit, and a click to bring the window back.
//!
//! It runs on a thread of its own with a hidden window for the shell's
//! messages. The app sets what it shows ([`set_badge`]) and gets clicks as
//! [`ShellEvent`]s, as from the taskbar buttons. A second start of Vorkiri
//! asks the running one to show its window instead ([`already_running`]).

use std::sync::{Mutex, OnceLock};

/// Something the user did outside the window (tray menu, taskbar buttons).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellEvent {
    Open,
    Unread,
    Quit,
    ToggleMute,
    ToggleDeafen,
    ToggleCamera,
    HangUp,
    /// A `sivryn://` invite arrived from another start (see `links::take`).
    Invite,
}

/// What the tray icon's corner shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    Online,
    Unread(u32),
    Idle,
    Busy,
    Offline,
    /// In a call: a green bubble, filled while speaking.
    Voice {
        speaking: bool,
    },
}

#[cfg(test)]
#[test]
fn daily10_tray_actions() {
    use ShellEvent::*;
    assert!(quick_actions(false, 0).is_empty());
    assert_eq!(quick_actions(false, 3), vec![Unread]);
    assert_eq!(quick_actions(true, 1), vec![Unread, ToggleMute, ToggleDeafen, HangUp]);
}
impl Badge {
    fn color(self) -> [u8; 3] {
        match self {
            Badge::Online | Badge::Voice { .. } => [35, 165, 90],
            Badge::Unread(_) => [255, 138, 55],
            Badge::Idle => [240, 178, 50],
            Badge::Busy => [242, 63, 67],
            Badge::Offline => [128, 132, 142],
        }
    }
}

/// Labels of the tray menu (in the app's language).
#[derive(Clone)]
pub struct Labels {
    pub open: String,
    pub unread: String,
    pub mute: String,
    pub unmute: String,
    pub deafen: String,
    pub undeafen: String,
    pub leave: String,
    pub quit: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quick {
    pub call: bool,
    pub muted: bool,
    pub deaf: bool,
    pub unread: u32,
}
static QUICK: Mutex<Quick> = Mutex::new(Quick { call: false, muted: false, deaf: false, unread: 0 });
pub fn set_quick(value: Quick) {
    *QUICK.lock().unwrap_or_else(|e| e.into_inner()) = value;
}
fn quick_actions(call: bool, unread: u32) -> Vec<ShellEvent> {
    let mut list = Vec::new();
    if unread > 0 {
        list.push(ShellEvent::Unread);
    }
    if call {
        list.extend([ShellEvent::ToggleMute, ShellEvent::ToggleDeafen, ShellEvent::HangUp]);
    }
    list
}
static EVENTS: OnceLock<tokio::sync::mpsc::UnboundedSender<ShellEvent>> = OnceLock::new();
static BADGE: Mutex<Badge> = Mutex::new(Badge::Online);
static LABELS: OnceLock<Labels> = OnceLock::new();

/// Hands an event to the app.
pub fn send(event: ShellEvent) {
    tracing::debug!(?event, "tray event sent");
    if let Some(tx) = EVENTS.get() {
        let _ = tx.send(event);
    }
}

/// Sets what the icon shows (picked up within a tenth of a second).
pub fn set_badge(badge: Badge) {
    *BADGE.lock().unwrap_or_else(|e| e.into_inner()) = badge;
}

/// Starts the tray icon; events arrive on the returned channel.
pub fn start(labels: Labels) -> tokio::sync::mpsc::UnboundedReceiver<ShellEvent> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let _ = EVENTS.set(tx);
    let _ = LABELS.set(labels);
    #[cfg(windows)]
    if let Err(e) = std::thread::Builder::new().name("sivryn-tray".into()).spawn(imp::run) {
        tracing::warn!(error = %e, "could not start the tray icon");
    }
    rx
}

/// Takes the icon away (before quitting: an icon left behind stays until
/// the mouse passes over it).
pub fn remove() {
    #[cfg(windows)]
    imp::remove();
}

/// Whether Vorkiri already runs; if so, it was asked to show its window and
/// this process should end.
pub fn already_running(link: Option<&str>) -> bool {
    // A development profile runs next to the usual client.
    if crate::settings::profile().is_some() {
        return false;
    }
    #[cfg(windows)]
    return imp::already_running(link);
    #[cfg(not(windows))]
    {
        let _ = link;
        false
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        ASFW_ANY, AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
        DestroyMenu, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, GetSystemMetrics, HICON, MF_SEPARATOR,
        MF_STRING, MSG, PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SMTO_ABORTIFHUNG,
        SendMessageTimeoutW, SetForegroundWindow, SetTimer, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
        TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_COPYDATA, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER,
        WNDCLASSW, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::{BADGE, Badge, LABELS, ShellEvent, send};
    use crate::native_icon;

    const CLASS: PCWSTR = w!("Vorkiri25Tray");
    /// The shell's notifications about the icon.
    const WM_TRAY: u32 = WM_APP + 1;
    /// Another Vorkiri start asks to show the window.
    const WM_SHOW: u32 = WM_APP + 2;
    /// `WM_COPYDATA` tag of a `sivryn://` link from another start.
    const COPY_LINK: usize = 0x5356_4c4b;
    const MENU_OPEN: usize = 1;
    const MENU_QUIT: usize = 3;

    /// "TaskbarCreated": Explorer restarted and the icon must be added again.
    static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
    /// The hidden window the icon belongs to.
    static WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    pub fn remove() {
        let window = WINDOW.load(Ordering::Relaxed);
        if window != 0 {
            // SAFETY: removes our own icon; harmless if it is already gone.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data(HWND(window as *mut _)));
            }
        }
    }

    pub fn already_running(link: Option<&str>) -> bool {
        // SAFETY: a named mutex held for the life of the process; the shell
        // window of the running instance gets a posted message.
        unsafe {
            let _mutex = CreateMutexW(None, true, w!("Local\\Vorkiri25.Desktop.Instance"));
            if GetLastError() != ERROR_ALREADY_EXISTS {
                // Kept on purpose: it marks this process until it ends.
                std::mem::forget(_mutex);
                return false;
            }
            // Its notification area window comes up a moment after it starts.
            let mut window = None;
            for _ in 0..50 {
                window = FindWindowW(CLASS, PCWSTR::null()).ok();
                if window.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            let answers = |window: HWND, msg: u32, lparam: LPARAM| {
                SendMessageTimeoutW(window, msg, WPARAM(0), lparam, SMTO_ABORTIFHUNG, 3000, None).0 != 0
            };
            let Some(window) = window.filter(|w| answers(*w, WM_NULL, LPARAM(0))) else {
                // Stuck before it got that far, or hung: starting another
                // one would only hand over to it again.
                tracing::warn!("the running Vorkiri doesn't respond");
                crate::diagnostics::message_box(
                    crate::i18n::t("startup.failed_title"),
                    crate::i18n::t("startup.not_responding"),
                );
                return true;
            };
            // The running one may bring its window to the front.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            if let Some(link) = link {
                // Copied into the receiving process while this call waits.
                let data =
                    COPYDATASTRUCT { dwData: COPY_LINK, cbData: link.len() as u32, lpData: link.as_ptr() as *mut _ };
                answers(window, WM_COPYDATA, LPARAM(&data as *const _ as isize));
            }
            let _ = PostMessageW(Some(window), WM_SHOW, WPARAM(0), LPARAM(0));
            true
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn icon(badge: Badge) -> Option<HICON> {
        // SAFETY: a plain system metric.
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64) as u32;
        let mut image = native_icon::logo(size);
        match badge {
            Badge::Voice { speaking } => native_icon::badge(&mut image, badge.color(), size as f32 * 0.3, speaking),
            _ => native_icon::badge(&mut image, badge.color(), size as f32 * 0.22, true),
        }
        native_icon::to_hicon(&image)
    }

    fn data(window: HWND) -> NOTIFYICONDATAW {
        let mut tip = [0u16; 128];
        let n = super::QUICK.lock().unwrap_or_else(|e| e.into_inner()).unread;
        let title = if n > 0 { format!("Vorkiri · {n}") } else { "Vorkiri".into() };
        for (t, c) in tip.iter_mut().zip(title.encode_utf16()) {
            *t = c;
        }
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            szTip: tip,
            ..Default::default()
        }
    }

    /// Adds the icon (or replaces its picture) with the current badge.
    /// Returns the badge shown, or `None` if the shell didn't take it.
    fn show(window: HWND, add: bool) -> Option<Badge> {
        let badge = *BADGE.lock().unwrap_or_else(|e| e.into_inner());
        let mut nid = data(window);
        let hicon = icon(badge)?;
        nid.hIcon = hicon;
        // SAFETY: a filled-in structure for our own window; the icon is
        // copied by the shell and can be destroyed right after.
        unsafe {
            let ok = Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &nid).as_bool();
            let _ = DestroyIcon(hicon);
            ok.then_some(badge)
        }
    }

    fn menu(window: HWND) {
        let Some(labels) = LABELS.get() else { return };
        // SAFETY: a popup menu owned and destroyed here; the window comes to
        // the front first so the menu closes when clicking elsewhere.
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let (open, quit) = (wide(&labels.open), wide(&labels.quit));
            let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, PCWSTR(open.as_ptr()));
            let q = *super::QUICK.lock().unwrap_or_else(|e| e.into_inner());
            let actions = super::quick_actions(q.call, q.unread);
            for (index, action) in actions.iter().enumerate() {
                let text = match action {
                    ShellEvent::Unread => format!("{} ({})", labels.unread, q.unread),
                    ShellEvent::ToggleMute => if q.muted { &labels.unmute } else { &labels.mute }.clone(),
                    ShellEvent::ToggleDeafen => if q.deaf { &labels.undeafen } else { &labels.deafen }.clone(),
                    ShellEvent::HangUp => labels.leave.clone(),
                    _ => continue,
                };
                let buf = wide(&text);
                let _ = AppendMenuW(menu, MF_STRING, 10 + index, PCWSTR(buf.as_ptr()));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, PCWSTR(quit.as_ptr()));
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            let _ = SetForegroundWindow(window);
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, window, None);
            let _ = DestroyMenu(menu);
            match chosen.0 as usize {
                MENU_OPEN => send(ShellEvent::Open),
                MENU_QUIT => send(ShellEvent::Quit),
                id if id >= 10 => {
                    if let Some(action) = actions.get(id - 10) {
                        let now = *super::QUICK.lock().unwrap_or_else(|e| e.into_inner());
                        if matches!(action, ShellEvent::Unread)
                            || (now.call && now.muted == q.muted && now.deaf == q.deaf)
                        {
                            send(*action);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    thread_local! {
        static SHOWN: std::cell::Cell<Option<Badge>> = const { std::cell::Cell::new(None) };
    }

    extern "system" fn proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_TRAY => match lparam.0 as u32 {
                WM_LBUTTONUP => send(ShellEvent::Open),
                WM_RBUTTONUP => menu(window),
                _ => {}
            },
            WM_SHOW => send(ShellEvent::Open),
            WM_COPYDATA => {
                // SAFETY: WM_COPYDATA's lParam points to a COPYDATASTRUCT valid during this call.
                let data = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
                if data.dwData == COPY_LINK && !data.lpData.is_null() {
                    // SAFETY: cbData bytes at lpData, as sent by `already_running`.
                    let bytes = unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
                    if let Some(invite) = std::str::from_utf8(bytes).ok().and_then(crate::links::parse) {
                        crate::links::set_pending(invite);
                        send(ShellEvent::Invite);
                    }
                }
                return LRESULT(1);
            }
            WM_TIMER => {
                let wanted = *BADGE.lock().unwrap_or_else(|e| e.into_inner());
                match SHOWN.with(|s| s.get()) {
                    // Not in the notification area yet (the shell wasn't
                    // ready, e.g. right after signing in): try again.
                    None => SHOWN.with(|s| s.set(show(window, true))),
                    Some(shown) if shown != wanted => {
                        if let Some(shown) = show(window, false) {
                            SHOWN.with(|s| s.set(Some(shown)));
                        }
                    }
                    Some(_) => {}
                }
            }
            m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
                SHOWN.with(|s| s.set(show(window, true)));
            }
            // SAFETY: default handling for everything else.
            _ => return unsafe { DefWindowProcW(window, msg, wparam, lparam) },
        }
        LRESULT(0)
    }

    pub fn run() {
        // SAFETY: a window class and hidden window owned by this thread, with
        // its message loop until the process ends.
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return };
            TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassW(&class);
            let Ok(window) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("Vorkiri"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                None,
            ) else {
                return;
            };
            WINDOW.store(window.0 as isize, Ordering::Relaxed);
            SHOWN.with(|s| s.set(show(window, true)));
            SetTimer(Some(window), 1, 100, None);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(window));
        }
    }
}
