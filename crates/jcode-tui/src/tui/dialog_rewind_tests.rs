use super::*;

fn target(id: &str, prompt: &str, files: bool) -> RewindCheckpoint {
    RewindCheckpoint {
        id: id.into(),
        target_kind: crate::protocol::RewindTargetKind::UserPrompt,
        message_index: 999,
        prompt: prompt.into(),
        timestamp: None,
        can_restore_files: files,
        changed_file_count: usize::from(files),
    }
}

#[test]
fn rewind_dialog_current_is_safe_and_filter_keeps_immutable_target_and_explicit_modes() {
    for (number, mode) in [
        (1, RewindMode::ConversationAndFiles),
        (2, RewindMode::ConversationOnly),
        (3, RewindMode::FilesOnly),
    ] {
        let mut dialog = Dialog::rewind_loading();
        let checkpoints = vec![
            target("old", "same title", false),
            target("stable", "same title\n日本語", true),
        ];
        dialog.set_rewind_checkpoints(checkpoints.clone());
        dialog.handle_key(KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(
            dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE),
            DialogKey::Close
        );
        dialog = Dialog::rewind_loading();
        dialog.set_rewind_checkpoints(checkpoints);
        for ch in "日本語".chars() {
            dialog.handle_key(KeyCode::Char(ch), KeyModifiers::NONE);
        }
        assert_eq!(
            dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE),
            DialogKey::Handled
        );
        assert!(
            matches!(&dialog.stack.last().unwrap().route, Route::RewindModes(id) if id=="stable")
        );
        assert_eq!(
            dialog.handle_key(KeyCode::Char(char::from(b'0' + number)), KeyModifiers::ALT),
            DialogKey::Handled
        );
        assert_eq!(
            dialog.handle_key(KeyCode::Char(char::from(b'0' + number)), KeyModifiers::NONE),
            DialogKey::Rewind("stable".into(), mode)
        );
        assert_eq!(
            dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE),
            DialogKey::Handled
        );
    }
}

#[test]
fn rewind_dialog_only_offers_file_modes_for_restorable_user_targets() {
    for assistant in [false, true] {
        let mut row = target("only", "kept message", assistant);
        if assistant {
            row.target_kind = crate::protocol::RewindTargetKind::AssistantMessage;
        }
        let mut dialog = Dialog::rewind_loading();
        dialog.set_rewind_checkpoints(vec![row]);
        dialog.handle_key(KeyCode::Up, KeyModifiers::NONE);
        dialog.handle_key(KeyCode::Up, KeyModifiers::NONE);
        dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
        let text = super::tests::screen(&dialog, 90, 14);
        assert!(!text.contains("Restore files only"));
        assert!(!text.contains("Restore conversation and files"));
        assert_eq!(
            dialog.handle_key(KeyCode::Char('1'), KeyModifiers::NONE),
            DialogKey::Rewind("only".into(), RewindMode::ConversationOnly)
        );
    }
}

#[test]
fn rewind_dialog_sanitizes_compact_unicode_rows_at_small_terminal_sizes() {
    let mut row = target("stable", "界👩‍💻e\u{301}\x1b[31mred\x07\nsecond", true);
    row.timestamp = Some("now\n\x1b]title\x07".into());
    let mut dialog = Dialog::rewind_loading();
    dialog.set_rewind_checkpoints(vec![row]);
    for detail in [false, true] {
        if detail {
            dialog.handle_key(KeyCode::Up, KeyModifiers::NONE);
            dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
        }
        for width in 1..=90 {
            for height in 1..=12 {
                let text = super::tests::screen(&dialog, width, height);
                assert!(
                    !text.chars().any(char::is_control),
                    "{width}x{height}: {text:?}"
                );
            }
        }
    }
}
