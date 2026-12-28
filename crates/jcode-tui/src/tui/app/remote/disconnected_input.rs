use super::super::commands_dispatch::dispatch_local_command;
use super::{App, ctrl_bracket_fallback_to_esc, handle_remote_char_input, input};
use crate::tui::core::{next_char_boundary, prev_char_boundary};
use anyhow::Result;
use crossterm::event::KeyEventKind;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
pub(super) fn handle_ctrl_kill_to_end(
    app: &mut App,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> bool {
    // Match the local draft semantics before remote navigation can claim Ctrl+K.
    // Ctrl+Shift+K remains reserved for scrolling.
    if modifiers.contains(KeyModifiers::CONTROL)
        && !modifiers.contains(KeyModifiers::SHIFT)
        && matches!(code, KeyCode::Char('k'))
        && !app.input.is_empty()
    {
        input::delete_input_to_end(app);
        return true;
    }

    false
}

fn handle_disconnected_local_command(app: &mut App, trimmed: &str) -> bool {
    let handled = dispatch_local_command(app, trimmed);

    if handled {
        if trimmed.starts_with('/') {
            crate::telemetry::record_command_family(trimmed);
        }
        app.input.clear();
        app.cursor_pos = 0;
        app.reset_tab_completion();
        app.sync_model_picker_preview_from_input();
        app.clear_input_undo_history();
    }

    handled
}

fn queue_message_for_reconnect(app: &mut App) {
    // Check before taking the draft: a pasted API key must be rejected here,
    // not staged into the reconnect queue and sent to the model after
    // reconnect. Pending-login input submits through the login flow instead.
    if app.intercept_login_or_chat_key() {
        return;
    }
    input::promote_dropped_images(app);
    let trimmed = app.input.trim().to_string();
    if trimmed.is_empty() {
        return;
    }

    if trimmed.starts_with('/') {
        if handle_disconnected_local_command(app, &trimmed) {
            return;
        }
        app.set_status_notice("This command requires a live connection");
        return;
    }

    let prepared = input::take_prepared_input(app);
    // The watcher may finish before History arrives. Once a receipt was
    // known to be unresolved, never promote this offline Enter to a send.
    if let Some(notice) = app.hosted_input_block() {
        app.hold_deferred_hosted_input(prepared, notice);
        return;
    }
    input::stage_queued_input(app, prepared);
    if crate::tui::is_ssh_remote() {
        crate::tui::request_immediate_ssh_reconnect();
    }

    let queued_count = app.queued_messages.len();
    app.set_status_notice(format!(
        "Queued for send after reconnect ({} message{})",
        queued_count,
        if queued_count == 1 { "" } else { "s" }
    ));
}

#[cfg(test)]
pub(in crate::tui::app) fn handle_disconnected_key(
    app: &mut App,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> Result<()> {
    handle_disconnected_key_internal(app, code, modifiers, None)
}

// A receipt can resolve between Ctrl+S and a repeated Enter. Review must
// require a new key press even after the local witness is gone.
pub(super) fn ignore_hosted_enter_repeat(app: &App, event: &KeyEvent) -> bool {
    event.kind == KeyEventKind::Repeat
        && (event.code == KeyCode::Enter || input::is_alternate_enter(event.code, event.modifiers))
        && app.hosted_input_guard()
        && !crate::tui::is_ssh_remote()
}

pub(in crate::tui::app) fn handle_disconnected_key_event(
    app: &mut App,
    event: KeyEvent,
) -> Result<()> {
    if ignore_hosted_enter_repeat(app, &event) {
        return Ok(());
    }
    handle_disconnected_key_internal(
        app,
        event.code,
        event.modifiers,
        input::text_input_for_key_event(&event),
    )
}

fn handle_disconnected_key_internal(
    app: &mut App,
    code: KeyCode,
    modifiers: KeyModifiers,
    text_input: Option<String>,
) -> Result<()> {
    let mut code = code;
    let mut modifiers = modifiers;
    ctrl_bracket_fallback_to_esc(&mut code, &mut modifiers);

    if app.handle_ssh_login_key(code, modifiers, text_input.as_deref()) {
        return Ok(());
    }

    if input::handle_scroll_overlay_key(app, code)? {
        return Ok(());
    }

    // The relay may disappear after it delivered a terminal error. F2
    // needs only the saved session, not a working connection to that relay.
    if app.handle_local_resume_key(code, modifiers) {
        return Ok(());
    }

    if input::handle_account_shortcut(app, code, modifiers) {
        return Ok(());
    }

    if handle_ctrl_kill_to_end(app, code, modifiers) {
        return Ok(());
    }

    if input::handle_navigation_shortcuts(app, code, modifiers) {
        return Ok(());
    }

    if input::handle_ctrl_alt_word_navigation(app, code, modifiers) {
        return Ok(());
    }

    if modifiers.contains(KeyModifiers::CONTROL) {
        match code {
            KeyCode::Char('c') | KeyCode::Char('d') => {
                app.handle_quit_request();
                return Ok(());
            }
            KeyCode::Char('l') if !app.diff_pane_visible() => {
                app.clear_view_terminal_style();
                return Ok(());
            }
            _ => {
                if input::handle_control_key(app, code) {
                    return Ok(());
                }
            }
        }
    }

    let macos_option_shortcut =
        crate::tui::keybind::shortcut_char_for_macos_option_key(code, modifiers);
    if modifiers.contains(KeyModifiers::ALT) && input::handle_alt_key(app, code) {
        return Ok(());
    }
    if let Some(shortcut) = macos_option_shortcut
        && input::handle_alt_key(app, KeyCode::Char(shortcut))
    {
        return Ok(());
    }

    if modifiers.contains(KeyModifiers::SUPER) {
        match code {
            KeyCode::Backspace | KeyCode::Delete | KeyCode::Char('\u{7f}') => {
                input::delete_input_to_start(app);
                return Ok(());
            }
            KeyCode::Left | KeyCode::Home | KeyCode::Char('a') => {
                app.cursor_pos = 0;
                return Ok(());
            }
            KeyCode::Right | KeyCode::End | KeyCode::Char('e') => {
                app.cursor_pos = app.input.len();
                return Ok(());
            }
            KeyCode::Char('z') => {
                app.undo_input_change();
                return Ok(());
            }
            KeyCode::Char('x') => {
                input::cut_input_line_to_clipboard(app);
                return Ok(());
            }
            KeyCode::Char('v') => {
                app.paste_from_clipboard();
                return Ok(());
            }
            // Cmd+L mirrors Ctrl+L: terminal-style clear (blank spacer
            // pushes the transcript up into scrollback).
            KeyCode::Char('l') => {
                app.clear_view_terminal_style();
                return Ok(());
            }
            _ => {}
        }
    }

    if input::is_alternate_enter(code, modifiers) {
        queue_message_for_reconnect(app);
        return Ok(());
    }

    if app.new_terminal_key_matches(code, modifiers) {
        app.handle_new_terminal_hotkey();
        return Ok(());
    }

    if app.open_resume_key_matches(code, modifiers) {
        app.open_session_picker();
        return Ok(());
    }

    if crate::tui::app::input::newline::enter_inserts_newline(app, code, modifiers) {
        return Ok(());
    }

    if let Some(text) = text_input.or_else(|| input::text_input_for_key(code, modifiers)) {
        input::handle_text_input(app, &text);
        return Ok(());
    }

    // Never fall through and insert literal text for unhandled Ctrl+key chords. This stays after
    // text_input so Ctrl+Alt/AltGr symbols delivered as final printable text still work.
    if modifiers.contains(KeyModifiers::CONTROL) {
        return Ok(());
    }

    match code {
        KeyCode::Char(c) => handle_remote_char_input(app, c),
        KeyCode::Backspace => {
            if app.cursor_pos > 0 {
                let prev = prev_char_boundary(&app.input, app.cursor_pos);
                app.remember_input_undo_state();
                app.input.drain(prev..app.cursor_pos);
                app.cursor_pos = prev;
                app.reset_tab_completion();
                app.sync_model_picker_preview_from_input();
            }
        }
        KeyCode::Delete => {
            if app.cursor_pos < app.input.len() {
                let next = next_char_boundary(&app.input, app.cursor_pos);
                app.remember_input_undo_state();
                app.input.drain(app.cursor_pos..next);
                app.reset_tab_completion();
                app.sync_model_picker_preview_from_input();
            }
        }
        KeyCode::Left => {
            if app.cursor_pos > 0 {
                app.cursor_pos = prev_char_boundary(&app.input, app.cursor_pos);
            }
        }
        KeyCode::Right => {
            if app.cursor_pos < app.input.len() {
                app.cursor_pos = next_char_boundary(&app.input, app.cursor_pos);
            }
        }
        KeyCode::Home => app.cursor_pos = 0,
        KeyCode::End => app.cursor_pos = app.input.len(),
        KeyCode::Tab => {
            app.autocomplete();
        }
        KeyCode::Enter => {
            queue_message_for_reconnect(app);
        }
        KeyCode::Up | KeyCode::PageUp => {
            let inc = if code == KeyCode::PageUp { 10 } else { 1 };
            app.scroll_up(inc);
        }
        KeyCode::Down | KeyCode::PageDown => {
            let dec = if code == KeyCode::PageDown { 10 } else { 1 };
            app.scroll_down(dec);
        }
        KeyCode::Esc => {
            app.follow_chat_bottom();
            input::clear_input_for_escape(app);
        }
        _ => {}
    }

    Ok(())
}
