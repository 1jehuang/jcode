// Purpose: Map key and mouse events to remote transcript scroll deltas.
use super::*;

pub(super) fn key_scroll_delta(key: &KeyEvent) -> Option<i32> {
    match key.code {
        KeyCode::Up => Some(-1),
        KeyCode::PageUp => Some(-10),
        KeyCode::Down => Some(1),
        KeyCode::PageDown => Some(10),
        _ => None,
    }
}

pub(super) fn mouse_scroll_delta(mouse: &MouseEvent) -> Option<i32> {
    match mouse.kind {
        MouseEventKind::ScrollUp => Some(-1),
        MouseEventKind::ScrollDown => Some(1),
        MouseEventKind::ScrollLeft => Some(-1),
        MouseEventKind::ScrollRight => Some(1),
        _ => None,
    }
}
