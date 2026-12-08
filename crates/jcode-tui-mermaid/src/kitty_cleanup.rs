use super::*;

/// Take terminal control sequences that delete Kitty image allocations evicted
/// from the in-process caches. Exposed for TUI teardown, where there may be no
/// later frame in which an image widget can carry the deferred cleanup.
pub fn take_terminal_image_cleanup_payload() -> String {
    let mut payload = kitty_classic::take_placement_cleanup();
    payload.push_str(&viewport_render::take_kitty_delete_payloads());
    payload
}

/// Attach pending Kitty deletion commands to the first cell of an ordinary TUI
/// frame. Escape sequences are zero-width, so preserving the original symbol
/// keeps the rendered frame visually unchanged even when no image remains.
pub fn render_pending_terminal_image_cleanup(buf: &mut Buffer) -> bool {
    let area = *buf.area();
    if area.width == 0 || area.height == 0 {
        return false;
    }
    let payload = take_terminal_image_cleanup_payload();
    if payload.is_empty() {
        return false;
    }
    let Some(cell) = buf.cell_mut((area.left(), area.top())) else {
        return false;
    };
    let existing = cell.symbol().to_string();
    let mut symbol = String::with_capacity(payload.len() + existing.len());
    symbol.push_str(&payload);
    symbol.push_str(&existing);
    cell.set_symbol(&symbol);
    true
}
