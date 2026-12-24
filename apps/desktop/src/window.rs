//! Window chrome: the app icon and a title bar colored like the app.

type Size = (u32, u32);

pub fn launch_sizes(first_run: bool) -> (Size, Size) {
    if first_run { ((652, 464), (440, 340)) } else { ((1280, 800), (900, 560)) }
}

/// The frame fills the client area, so its height is not a sizing hint.
/// Measure the natural end of each column, even below a scroll boundary.
pub fn entry_size(doc: &blitz_dom::BaseDocument) -> Option<Size> {
    let find = |selector| doc.get_node(doc.query_selector(selector).ok()??);
    if find(".home25").is_some() {
        return Some(launch_sizes(true).0);
    }
    if let Some(frame) = find(".box25") {
        let pane = find(".pane25")?;
        let mut content = 0.0_f32;
        for part in [Some(pane), find(".rail25")].into_iter().flatten() {
            let layout = &part.final_layout;
            if let Some(last) = part.children.iter().rev().filter_map(|&id| doc.get_node(id)).find(|n| n.is_element()) {
                let bottom = last.final_layout.location.y + last.final_layout.size.height + layout.padding.bottom;
                content = content.max(bottom);
            }
        }
        let chrome = frame.final_layout.size.height - pane.final_layout.size.height;
        let height = (chrome + content).ceil() as u32 + 32;
        return Some((1042, height.next_multiple_of(16).clamp(352, 768)));
    }
    if find(".net-before").is_some() {
        return Some((900, 600));
    }
    if let Some(login) = find(".login-card") {
        let layout = &login.final_layout;
        let height = layout.size.height + layout.scroll_height().max(0.0);
        return Some((452, ((height / 0.88).ceil() as u32).clamp(340, 760)));
    }
    // Keep the current window while a saved session is being restored.
    find(".app").map(|_| launch_sizes(false).0)
}

pub fn fit_first_run(window: &winit::window::Window, doc: &blitz_dom::BaseDocument) {
    use std::cell::Cell;
    use winit::dpi::LogicalSize;
    // The single first-run window stops tracking layout as soon as chat opens.
    thread_local! { static LAST: Cell<Option<Size>> = const { Cell::new(None) }; }
    let (chat, minimum) = launch_sizes(false);
    if LAST.get() == Some(chat) || window.is_minimized() == Some(true) {
        return;
    }
    let Some(target) = entry_size(doc) else { return };
    if target == chat {
        window.set_min_inner_size(Some(LogicalSize::<u32>::from(minimum)));
    }
    if window.is_maximized() || window.fullscreen().is_some() {
        if target == chat {
            LAST.set(Some(chat));
        }
        return;
    }
    // A drag or Windows snap takes precedence over auto-fit for the rest of
    // this wizard. Compare with the actual client area after work-area clamping.
    let wizard = doc.query_selector(".box25").ok().flatten().is_some();
    thread_local! {
        static APPLIED: Cell<Option<Size>> = const { Cell::new(None) };
        static MANUAL: Cell<bool> = const { Cell::new(false) };
    }
    let scale = window.scale_factor();
    let current = || window.inner_size().to_logical::<u32>(scale).into();
    if wizard {
        if MANUAL.get() || APPLIED.get().is_some_and(|size| size != current()) {
            MANUAL.set(true);
            return;
        }
    } else {
        MANUAL.set(false);
        APPLIED.set(None);
    }
    if LAST.get() == Some(target) {
        return;
    }
    LAST.set(Some(target));
    let size = LogicalSize::<u32>::from(target).to_physical::<u32>(scale);
    #[cfg(windows)]
    if imp::fit_to_work_area(window, size) {
        APPLIED.set(wizard.then(current));
        return;
    }
    let _ = window.request_inner_size(size);
    APPLIED.set(wizard.then_some(target));
}

/// The Sivryn mark for the title bar and taskbar (64×64 RGBA).
pub fn icon() -> Option<winit::window::Icon> {
    winit::window::Icon::from_rgba(include_bytes!("../assets/icons/icon-64.rgba").to_vec(), 64, 64).ok()
}

/// The theme of the last [`style_title_bar`] (0 unset, 1 light, 2 dark).
static TITLE_THEME: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Colors the title bar to match the server rail (`--bg-0`) on Windows 11.
/// The window may not exist yet right after launch, so this retries briefly.
pub async fn style_title_bar(dark: bool) {
    TITLE_THEME.store(if dark { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
    #[cfg(windows)]
    for _ in 0..50 {
        if imp::apply(dark) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    #[cfg(not(windows))]
    let _ = dark;
}

/// Colors the title bar again (after showing the window from the
/// notification area: one that started hidden may have missed it).
pub fn restyle_title_bar() {
    #[cfg(windows)]
    match TITLE_THEME.load(std::sync::atomic::Ordering::Relaxed) {
        0 => {}
        theme => {
            imp::apply(theme == 2);
        }
    }
}

/// Whether Sivryn's window has the keyboard focus right now.
pub fn is_focused() -> bool {
    #[cfg(windows)]
    return imp::is_focused();
    #[cfg(not(windows))]
    true
}

/// Flashes the taskbar button until the window gets focus.
pub fn flash() {
    #[cfg(windows)]
    imp::flash();
}

/// Brings the window to the front (e.g. after clicking a notification),
/// also when it was hidden to the notification area.
pub fn bring_to_front() {
    blitz_shell::window_control::show_and_focus();
    restyle_title_bar();
    #[cfg(windows)]
    imp::bring_to_front();
}

/// The window's inner size in CSS pixels, e.g. to keep menus on screen.
pub fn client_size() -> Option<(f64, f64)> {
    #[cfg(windows)]
    return imp::client_size();
    #[cfg(not(windows))]
    None
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;

    /// 0x00BBGGRR from a #RRGGBB value.
    /// Resize only the registered HWND, preserving its center where possible.
    /// Work-area coordinates can be negative on a secondary display.
    pub fn fit_to_work_area(window: &winit::window::Window, size: winit::dpi::PhysicalSize<u32>) -> bool {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        };
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = window.window_handle() else { return false };
        let RawWindowHandle::Win32(raw) = handle.as_raw() else { return false };
        let hwnd = HWND(raw.hwnd.get() as _);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut outer = RECT::default();
        let mut client = RECT::default();
        // SAFETY: the live winit window owns this HWND; all rectangles are local outputs.
        unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !GetMonitorInfoW(monitor, &mut info).as_bool()
                || GetWindowRect(hwnd, &mut outer).is_err()
                || GetClientRect(hwnd, &mut client).is_err()
            {
                return false;
            }
            let work = info.rcWork;
            let ow = outer.right - outer.left;
            let oh = outer.bottom - outer.top;
            let width = (size.width as i32 + ow - client.right).min(work.right - work.left);
            let height = (size.height as i32 + oh - client.bottom).min(work.bottom - work.top);
            if width <= 0 || height <= 0 {
                return false;
            }
            let x = (outer.left + (ow - width) / 2).clamp(work.left, work.right - width);
            let y = (outer.top + (oh - height) / 2).clamp(work.top, work.bottom - height);
            if (x, y, width, height) == (outer.left, outer.top, ow, oh) {
                return true;
            }
            SetWindowPos(hwnd, None, x, y, width, height, SWP_NOACTIVATE | SWP_NOZORDER).is_ok()
        }
    }

    fn colorref(rgb: u32) -> COLORREF {
        COLORREF(((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff))
    }

    extern "system" fn collect(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut pid = 0;
        // SAFETY: plain window queries; `found` points to a live Vec below.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(hwnd).as_bool() {
                (*(found.0 as *mut Vec<HWND>)).push(hwnd);
            }
        }
        BOOL(1)
    }

    fn own_windows() -> Vec<HWND> {
        let mut windows: Vec<HWND> = Vec::new();
        // SAFETY: the callback only runs during this call.
        let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut windows as isize)) };
        windows
    }

    pub fn is_focused() -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        // SAFETY: plain window queries.
        unsafe {
            let fg = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(fg, Some(&mut pid));
            pid == std::process::id()
        }
    }

    pub fn flash() {
        use windows::Win32::UI::WindowsAndMessaging::{FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx};
        for hwnd in own_windows() {
            let info = FLASHWINFO {
                cbSize: size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
                uCount: 0,
                dwTimeout: 0,
            };
            // SAFETY: a correctly sized struct for our own window.
            unsafe {
                let _ = FlashWindowEx(&info);
            }
        }
    }

    pub fn bring_to_front() {
        use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow};
        if let Some(hwnd) = own_windows().into_iter().next() {
            // SAFETY: plain calls on our own window.
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }

    pub fn client_size() -> Option<(f64, f64)> {
        let hwnd = *own_windows().first()?;
        let mut rect = RECT::default();
        // SAFETY: plain queries on our own window.
        let (ok, dpi) = unsafe { (GetClientRect(hwnd, &mut rect).is_ok(), GetDpiForWindow(hwnd)) };
        if !ok || dpi == 0 {
            return None;
        }
        let scale = f64::from(dpi) / 96.0;
        Some((f64::from(rect.right - rect.left) / scale, f64::from(rect.bottom - rect.top) / scale))
    }

    pub fn apply(dark: bool) -> bool {
        // The app's window from Blitz, also while hidden (`own_windows` only
        // finds visible ones, so a start in the notification area found none).
        let mut windows: Vec<HWND> =
            blitz_shell::window_control::native_handles().into_iter().map(|h| HWND(h as *mut _)).collect();
        if windows.is_empty() {
            windows = own_windows();
        }
        let (caption, text) = if dark { (0x0e0f13, 0xebecf0) } else { (0xe4e6ec, 0x15161c) };
        for hwnd in &windows {
            let dark_mode = BOOL(dark as i32);
            // SAFETY: attributes are passed with their exact sizes.
            unsafe {
                let _ = DwmSetWindowAttribute(*hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark_mode).cast(), 4);
                let c = colorref(caption);
                let t = colorref(text);
                let _ = DwmSetWindowAttribute(*hwnd, DWMWA_CAPTION_COLOR, (&raw const c).cast(), 4);
                let _ = DwmSetWindowAttribute(*hwnd, DWMWA_TEXT_COLOR, (&raw const t).cast(), 4);
            }
        }
        !windows.is_empty()
    }
}
