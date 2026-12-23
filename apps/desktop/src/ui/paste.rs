//! Paste into the active composer only. Never monitor, save or upload clipboard data here.
use super::{AppState, ChannelId, Permissions};
use crate::{files, i18n::t};
use dioxus_native::prelude::dioxus_core::spawn_forever;
use dioxus_native::prelude::*;

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_IMAGE: std::cell::RefCell<Option<arboard::ImageData<'static>>> = const {std::cell::RefCell::new(None)};
}

// Probe formats only. Leave text (including mixed text + rich image copies) to Blitz.
#[cfg(all(windows, not(test)))]
fn image_version() -> Option<u32> {
    use windows::Win32::System::DataExchange::{
        GetClipboardSequenceNumber, IsClipboardFormatAvailable, RegisterClipboardFormatW,
    };
    use windows::core::w;
    const CF_UNICODETEXT: u32 = 13;
    const CF_DIBV5: u32 = 17;
    // SAFETY: query-only user32 calls; the registered format name is static UTF-16.
    unsafe {
        let version = GetClipboardSequenceNumber();
        if version == 0 || IsClipboardFormatAvailable(CF_UNICODETEXT).is_ok() {
            return None;
        }
        let png = RegisterClipboardFormatW(w!("PNG"));
        let image =
            IsClipboardFormatAvailable(CF_DIBV5).is_ok() || (png != 0 && IsClipboardFormatAvailable(png).is_ok());
        (image && version == GetClipboardSequenceNumber()).then_some(version)
    }
}
#[cfg(all(not(windows), not(test)))]
fn image_version() -> Option<u32> {
    None
}
#[cfg(test)]
fn image_version() -> Option<u32> {
    TEST_IMAGE.with(|clip| clip.borrow().is_some().then_some(1))
}

pub(super) fn available() -> bool {
    image_version().is_some()
}

#[cfg(not(test))]
fn read_image(version: u32) -> Result<arboard::ImageData<'static>, &'static str> {
    let error = t("chat.paste_error");
    if image_version() != Some(version) {
        return Err(error);
    }
    let image = arboard::Clipboard::new().and_then(|mut clip| clip.get_image()).map_err(|_| error)?;
    if image_version() != Some(version) {
        return Err(error);
    }
    Ok(image)
}

fn can_attach(state: AppState, ch: ChannelId) -> bool {
    *state.channel.peek() == Some(ch)
        && state.groups_ready.peek().contains(&ch)
        && state.find_channel(ch).is_some_and(|c| c.kind.has_messages())
        && state
            .channel_permissions(ch)
            .allows(Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::ATTACH_FILES)
}

pub(super) fn on_key(mut state: AppState, ch: ChannelId, e: &KeyboardEvent) -> bool {
    let mods = e.modifiers();
    if !mods.ctrl()
        || mods.alt()
        || mods.meta()
        || mods.shift()
        || e.is_composing()
        || !(e.code() == Code::KeyV || matches!(e.key(),Key::Character(c) if c.eq_ignore_ascii_case("v")))
    {
        return false;
    }
    let Some(version) = image_version() else {
        return false;
    };
    e.prevent_default();
    e.stop_propagation();
    if e.is_auto_repeating()
        || state.full_view.peek().is_some()
        || state.modal.peek().is_some()
        || state.settings_page.peek().is_some()
        || state.viewer.peek().is_some()
    {
        return true;
    }
    #[cfg(not(test))]
    if state.visible() != Some(ch) || state.session.peek().is_none() {
        return true;
    }
    if !can_attach(state, ch) {
        state.toast(t("chat.paste_denied"), true);
        return true;
    }
    {
        let mut map = state.composer.write();
        let c = map.entry(ch).or_default();
        if c.pasting || c.sending {
            return true;
        }
        if c.editing.is_some() {
            drop(map);
            state.toast(t("chat.paste_edit"), true);
            return true;
        }
        c.pasting = true;
    }
    let login = *state.scroll_session.peek();
    #[cfg(test)]
    let captured = TEST_IMAGE.with(|clip| clip.borrow().clone());
    spawn_forever(async move {
        let result = tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            let image = captured.filter(|_| version == 1).ok_or(t("chat.paste_error"))?;
            #[cfg(not(test))]
            let image = read_image(version)?;
            files::prepare_clipboard(image)
        })
        .await
        .unwrap_or_else(|_| Err(t("chat.paste_error")));
        if login != *state.scroll_session.peek() {
            return;
        }
        let valid = can_attach(state, ch);
        let mut map = state.composer.write();
        let Some(c) = map.get_mut(&ch) else {
            return;
        };
        if !std::mem::take(&mut c.pasting) || !valid || c.editing.is_some() {
            return;
        }
        match result {
            Ok(file) => c.files.push(file),
            Err(error) => {
                drop(map);
                state.toast(error, true);
            }
        }
    });
    true
}
