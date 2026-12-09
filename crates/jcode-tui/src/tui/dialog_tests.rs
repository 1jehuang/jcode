use super::*;
use crate::tui::BackgroundTaskRowStatus::*;

fn shell(id: &str) -> ShellTask {
    ShellTask {
        task_id: id.into(),
        label: format!("run {id}"),
        status: Running,
        runtime_secs: Some(12),
        exit_code: None,
        error: None,
        output: None,
    }
}

fn snapshot(shells: Vec<ShellTask>) -> TasksSnapshot {
    TasksSnapshot {
        shells,
        taken_at: Some(std::time::Instant::now()),
        ..Default::default()
    }
}

pub(crate) fn screen(dialog: &Dialog, width: u16, height: u16) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| dialog.render(frame, frame.area()))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn tasks_dialog_refresh_follows_identity_and_closes_missing_detail() {
    let mut dialog = Dialog::tasks(snapshot(vec![shell("one"), shell("two")]));
    assert_eq!(
        dialog.handle_key(KeyCode::Down, KeyModifiers::NONE),
        DialogKey::Handled
    );
    dialog.set_tasks(snapshot(vec![shell("two"), shell("one")]));
    assert_eq!(
        dialog.handle_key(KeyCode::Char('x'), KeyModifiers::NONE),
        DialogKey::StopTask(TaskTarget::Shell("one".into()))
    );
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&dialog.stack.last().unwrap().route, Route::TaskShell(id) if id == "one"));
    dialog.set_tasks(snapshot(vec![shell("two")]));
    assert_eq!(dialog.stack.len(), 1);
    assert_eq!(dialog.stack[0].route, Route::Tasks);
    assert_eq!(
        dialog.handle_key(KeyCode::Esc, KeyModifiers::NONE),
        DialogKey::Close
    );
}

#[test]
fn tasks_dialog_caps_completed_and_checks_modifiers_before_actions() {
    let mut shells: Vec<_> = (0..30)
        .map(|id| {
            let mut item = shell(&id.to_string());
            item.status = Completed;
            item
        })
        .collect();
    shells.push(shell("live"));
    let mut dialog = Dialog::tasks(snapshot(shells));
    assert_eq!(dialog.stack[0].items.len(), 11);
    for key in [
        KeyCode::Char('x'),
        KeyCode::Enter,
        KeyCode::Down,
        KeyCode::Esc,
    ] {
        for modifiers in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
        ] {
            assert_eq!(dialog.handle_key(key, modifiers), DialogKey::Handled);
            assert_eq!(dialog.stack.len(), 1);
            assert_eq!(dialog.stack[0].selected, 0);
        }
    }
    dialog.handle_key(KeyCode::End, KeyModifiers::NONE);
    assert_eq!(
        dialog.handle_key(KeyCode::Char('x'), KeyModifiers::NONE),
        DialogKey::Handled
    );
    assert_eq!(
        dialog.handle_key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        DialogKey::Close
    );
}

#[test]
fn tasks_dialog_unicode_controls_and_small_geometry_keep_single_rows() {
    let mut task = shell("one");
    task.label = "界👩‍💻e\u{301}\n\t\x1b[31mred\x1b[0m\x07".into();
    let mut dialog = Dialog::tasks(snapshot(vec![task]));
    for width in 1..=120 {
        for height in 1..=10 {
            let text = screen(&dialog, width, height);
            assert!(
                !text.chars().any(char::is_control),
                "{width}x{height}: {text:?}"
            );
            if width >= 12 && height >= 3 {
                assert!(text.contains('界'), "{width}x{height}: {text}");
            }
        }
    }
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(screen(&dialog, 90, 12).contains("Output not available from this client"));
    let mut task = shell("one");
    task.output = Some(Vec::new());
    dialog.set_tasks(snapshot(vec![task]));
    assert!(screen(&dialog, 90, 12).contains("No output yet"));
    dialog.tasks.as_mut().unwrap().shells[0].output =
        Some(vec!["old progress\r\t indented\x1b[31m red\x07".into()]);
    dialog.rebuild();
    assert!(screen(&dialog, 90, 12).contains("     indented red"));
}

#[test]
fn tasks_dialog_short_detail_keeps_latest_output_visible() {
    let mut task = shell("one");
    task.output = Some((0..10).map(|id| format!("progress-row-{id}")).collect());
    let mut dialog = Dialog::tasks(snapshot(vec![task]));
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    for height in 2..=18 {
        let text = screen(&dialog, 90, height);
        assert!(text.contains("progress-row-9"), "{height}: {text}");
        if height <= 8 {
            assert!(!text.contains("progress-row-0"), "{height}: {text}");
        }
    }
    dialog.tasks.as_mut().unwrap().shells[0].output = Some(vec!["final result".into()]);
    dialog.rebuild();
    assert!(screen(&dialog, 90, 4).contains("final result"));
    dialog.tasks.as_mut().unwrap().shells[0].output = None;
    dialog.rebuild();
    assert!(screen(&dialog, 90, 4).contains("Output not available from this client"));
}

#[test]
fn tasks_dialog_output_tail_is_bounded_and_keeps_latest_progress_and_indent() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("output");
    assert!(read_output_tail(&file, 10).is_none());
    std::fs::write(
        &file,
        format!(
            "{}\n{}\nold\rnew\n\t  final\x1b[31m red\x1b[0m\x07\n  \n",
            "secret".repeat(8000),
            (0..20)
                .map(|id| format!("row{id}"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    )
    .unwrap();
    let lines = read_output_tail(&file, 10).unwrap();
    assert_eq!(lines.len(), 10);
    assert_eq!(lines[0], "row12");
    assert_eq!(lines[8], "new");
    assert_eq!(lines[9], "      final red");
    assert!(lines.iter().all(|line| !line.contains("secret")));
    std::fs::write(&file, "x".repeat(100_000)).unwrap();
    assert_eq!(read_output_tail(&file, 10).unwrap()[0].len(), 16 * 1024);
    assert_eq!(read_output_tail(&file, 0), Some(Vec::new()));
}
