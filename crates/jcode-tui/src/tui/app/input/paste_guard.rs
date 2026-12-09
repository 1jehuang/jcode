//! Guard against the stray Enter key event some terminals (Windows Terminal /
//! conhost) deliver immediately after a bracketed paste that ends with a
//! newline. Without this, pasting multi-line text submitted the chat (#544).
//!
//! Paste events and key events are both handled on the TUI event-loop thread,
//! so a thread-local timestamp is sufficient and keeps `App` untouched.

use std::cell::Cell;
use std::time::{Duration, Instant};

const PASTE_ENTER_SUPPRESS_WINDOW: Duration = Duration::from_millis(150);

thread_local! {
    static LAST_PASTE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Record that a bracketed-paste event was just handled.
pub(super) fn note_paste() {
    LAST_PASTE.with(|cell| cell.set(Some(Instant::now())));
}

/// Returns true (and consumes the marker) when a bare Enter arrives within the
/// suppression window after a paste, meaning it belongs to the paste rather
/// than being a user submit.
pub(super) fn consume_paste_trailing_enter() -> bool {
    LAST_PASTE.with(|cell| {
        cell.take()
            .is_some_and(|at| at.elapsed() < PASTE_ENTER_SUPPRESS_WINDOW)
    })
}

/// Test hook: age the recorded paste so a subsequent Enter submits normally.
#[cfg(test)]
pub(in crate::tui::app) fn expire_for_test() {
    LAST_PASTE.with(|cell| cell.set(None));
}

/// Test hook: bytes of a real 1x1 PNG, for drop tests that need content
/// `load_dropped_image` accepts.
#[cfg(test)]
pub(crate) fn tiny_png_bytes_for_test() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(1, 1, image::Rgb([1, 2, 3])))
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

/// True for file extensions drag-and-drop paste treats as images.
fn has_image_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff"
            )
        })
}

/// Load a dropped image file as a provider-safe `(media_type, bytes)` pair.
///
/// The extension only decides whether to try. The media type comes from the
/// bytes, and BMP/ICO/TIFF are converted to PNG, because an unsupported image
/// block in history makes every later request fail (#1712). Returns `None`
/// when the file is not an image the model can view, so the caller falls back
/// to inserting the path as text.
pub(super) fn load_dropped_image(path: &std::path::Path) -> Option<(String, Vec<u8>)> {
    if !has_image_extension(path) {
        return None;
    }
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(error) => {
            crate::logging::info(&format!(
                "Dropped image {} could not be read, inserting the path instead: {error}",
                path.display()
            ));
            return None;
        }
    };
    match crate::image_normalize::normalize_image_bytes(data) {
        Ok(image) => Some((image.media_type.to_string(), image.data)),
        Err(reason) => {
            crate::logging::info(&format!(
                "dropped file {} not attached as image: {reason}",
                path.display()
            ));
            None
        }
    }
}

use super::*;

pub(in crate::tui::app) fn handle_paste(app: &mut App, text: String) {
    if let Some(dialog) = app.dialog.as_mut() {
        if dialog.paste_plugin_source(&text) {
            return;
        }
        app.close_dialog();
    }
    if app.append_ssh_login_input(&text) {
        return;
    }
    paste_guard::note_paste();
    if crate::tui::is_ssh_remote() {
        // Text paths refer to the remote machine. Do not stat/read laptop
        // files or download image URLs automatically while attached over SSH.
        handle_text_paste(app, text);
        app.set_status_notice("SSH paste: text only. File paths refer to the remote host; paste image bytes from the clipboard to attach an image.");
        return;
    }
    // Note: clipboard_image() is NOT checked here. Bracketed paste events from the
    // terminal always deliver text. Checking clipboard_image() here caused a bug where
    // text pastes were misidentified as images when the clipboard also had image data
    // (common on Wayland where apps advertise multiple MIME types). Image pasting is
    // handled by explicit clipboard shortcuts instead (Ctrl+V/Alt+V/Cmd+V smart-paste).
    if let Some(paths) = parse_dropped_paths(&text) {
        let item_count = paths.len();
        let mut image_count = 0;
        let mut file_count = 0;

        for (index, path) in paths.into_iter().enumerate() {
            if index > 0 {
                insert_input_text(app, " ");
            }

            if let Some((media_type, data)) = load_dropped_image(&path) {
                attach_image(
                    app,
                    media_type,
                    base64::engine::general_purpose::STANDARD.encode(data),
                );
                image_count += 1;
            } else {
                insert_input_text(app, &format_dropped_path(&path, item_count > 1));
                file_count += 1;
            }
        }

        let notice = match (image_count, file_count) {
            (images, 0) => format!(
                "Dropped {images} image{}",
                if images == 1 { "" } else { "s" }
            ),
            (0, files) => format!("Dropped {files} file{}", if files == 1 { "" } else { "s" }),
            (images, files) => format!(
                "Dropped {images} image{} and {files} file{}",
                if images == 1 { "" } else { "s" },
                if files == 1 { "" } else { "s" }
            ),
        };
        app.set_status_notice(notice);
    } else if let Some(url) = super::super::extract_image_url(&text) {
        crate::logging::info(&format!("Downloading image from pasted URL: {}", url));
        app.set_status_notice("Downloading image...");
        let session_id = active_clipboard_session_id(app);
        spawn_blocking_or_thread(move || {
            let content = download_image_url_content(&url).unwrap_or_else(|| {
                ClipboardPasteContent::Error("Failed to download image".to_string())
            });
            publish_clipboard_result(
                session_id,
                ClipboardPasteKind::ImageUrl {
                    fallback_text: Some(text),
                },
                content,
            );
        });
    } else {
        handle_text_paste(app, text);
    }
}
