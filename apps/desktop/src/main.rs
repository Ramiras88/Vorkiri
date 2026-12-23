//! Vorkiri desktop client (Dioxus Native: GPU-rendered UI without a webview).

// Release builds are GUI apps without a console window; debug builds keep the
// console for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod access;
mod autostart;
mod chat;
mod diagnostics;
mod emoji;
mod files;
mod handoff;
mod history;
mod hotkeys;
mod i18n;
mod links;
mod mentions;
mod messages;
mod native_icon;
mod network;
mod network_disk;
mod notify;
mod preview;
mod provision;
#[cfg(test)]
mod recovery_client;
mod session;
mod settings;
mod store;
mod taskbar;
mod tray;
mod ui;
mod updater;
mod video_surface;
mod window;

use dioxus_native::{LogicalSize, WindowAttributes};

fn main() {
    // Only the absence of an explicit selection allows the offline wizard.
    // Never recover a broken pin by silently starting another account.
    let first_run = std::env::var_os("VORKIRI_SERVER").is_none();
    if !first_run {
        if let Err(message) = sivryn_client_core::server_profile::activate() {
            diagnostics::message_box("Vorkiri", message);
            return;
        }
    } else if autostart::launched_at_sign_in() {
        return;
    }
    // First, so that even a start that dies early leaves a log behind.
    if !first_run {
        diagnostics::init();
        let settings = settings::Settings::load();
        i18n::set_language(settings.appearance.language);
        if autostart::launched_at_sign_in() && settings.start_minimized {
            return;
        }
    }
    // Already running (perhaps hidden in the notification area): that one
    // shows its window (and gets the invite link this was started with), this
    // one ends.
    let link: Option<String> = None;
    if tray::already_running(link.as_deref()) {
        tracing::info!("handed over to the running Vorkiri");
        return;
    }
    if let Some(invite) = link.as_deref().and_then(links::parse) {
        links::set_pending(invite);
    }
    links::register();
    sivryn_client_core::install_crypto_provider();
    ui::register_fonts();

    let hidden = false;
    let (initial, minimum) = window::launch_sizes(first_run);
    if first_run {
        blitz_shell::window_control::set_layout_handler(window::fit_first_run);
    }
    let window = WindowAttributes::default()
        .with_visible(!hidden)
        .with_title(concat!("Vorkiri · ", env!("VORKIRI_BUILD"), " · Ночная линия"))
        .with_window_icon(window::icon())
        .with_inner_size(LogicalSize::<u32>::from(initial))
        .with_min_inner_size(LogicalSize::<u32>::from(minimum));

    // dioxus-native runs a tokio runtime on the UI thread, so network futures
    // can be awaited directly from components.
    tracing::info!(hidden, "opening the window");
    let entry: fn() -> _ = if first_run { ui::FirstRun } else { ui::Launch };
    dioxus_native::launch_cfg(entry, Vec::new(), vec![Box::new(window)]);
    tracing::info!("window closed");
}
