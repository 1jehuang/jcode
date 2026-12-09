use super::*;
use crate::tui::plugin_command::PluginCommand;

fn populated() -> Dialog {
    let mut dialog = Dialog {
        stack: Vec::new(),
        tasks: None,
        status: None,
        plugin: Some(PluginState {
            directory: PathBuf::from("unused"),
            pending: None,
            snapshot: Snapshot {
                installed: vec![
                    serde_json::json!({"name":"lint", "marketplace":"tools", "scope":"user", "enabled":true}),
                    serde_json::json!({"name":"lint", "marketplace":"tools", "scope":"project", "enabled":false}),
                ],
                marketplaces: vec![serde_json::json!({"name":"tools"})],
                ..Default::default()
            },
        }),
    };
    dialog
        .stack
        .push(dialog.build(&Route::Plugin("installed".into())));
    dialog
}

#[test]
fn plugin_dialog_filter_and_scope_identity_survive_async_refresh() {
    let mut dialog = populated();
    for c in "lint".chars() {
        dialog.handle_key(KeyCode::Char(c), KeyModifiers::NONE);
    }
    assert_eq!(dialog.stack[0].visible().len(), 2);
    dialog.handle_key(KeyCode::Down, KeyModifiers::NONE);
    let (tx, rx) = mpsc::channel();
    let state = dialog.plugin.as_mut().unwrap();
    let mut update = state.snapshot.clone();
    update.installed.reverse();
    state.pending = Some(rx);
    tx.send(update).unwrap();
    assert!(dialog.refresh_plugin());
    assert_eq!(dialog.stack[0].filter, "lint");
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        dialog.stack.last().unwrap().route,
        Route::PluginDetail("installed".into(), "lint@tools".into(), "project".into())
    );
    assert_eq!(dialog.stack.last().unwrap().items[0].label, "enable");
    dialog.handle_key(KeyCode::Esc, KeyModifiers::NONE);
    dialog.handle_key(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(dialog.stack.len(), 1);
    assert!(dialog.stack[0].filter.is_empty());
}

#[test]
fn plugin_dialog_uninstall_defaults_to_cancel_and_busy_actions_are_disabled() {
    let mut dialog = populated();
    dialog.run(Some(ItemAction::Open(Route::PluginDetail(
        "installed".into(),
        "lint@tools".into(),
        "user".into(),
    ))));
    dialog.handle_key(KeyCode::End, KeyModifiers::NONE);
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(
        dialog.stack.last().unwrap().route,
        Route::PluginConfirm(_)
    ));
    assert_eq!(dialog.stack.last().unwrap().selected, 0);
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(dialog.plugin.as_ref().unwrap().pending.is_none());
    dialog.plugin.as_mut().unwrap().snapshot.busy = true;
    dialog.rebuild();
    assert!(
        dialog
            .stack
            .last()
            .unwrap()
            .items
            .iter()
            .all(|i| i.action.is_none())
    );
}

#[test]
fn plugin_dialog_marketplace_entry_survives_busy_worker() {
    let project = tempfile::tempdir().unwrap();
    let mut dialog = populated();
    let (tx, rx) = mpsc::channel();
    let state = dialog.plugin.as_mut().unwrap();
    state.directory = project.path().join("missing");
    state.snapshot.busy = true;
    state.pending = Some(rx);
    let mut completed = state.snapshot.clone();
    completed.busy = false;
    dialog.run(Some(ItemAction::Open(Route::PluginAddMarketplace)));
    let source = "./catalog with spaces 界";
    assert!(dialog.paste_plugin_source(source));
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        dialog.stack.last().unwrap().route,
        Route::PluginAddMarketplace
    );
    assert_eq!(dialog.stack.last().unwrap().filter, source);
    assert!(dialog.status.as_deref().is_some_and(|s| s.contains("busy")));
    assert!(dialog.plugin.as_ref().unwrap().pending.is_some());

    tx.send(completed).unwrap();
    assert!(dialog.refresh_plugin());
    assert_eq!(dialog.stack.last().unwrap().filter, source);
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(dialog.stack.len(), 1);
    assert!(dialog.status.is_none());
    assert!(dialog.plugin.as_ref().unwrap().snapshot.busy);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !dialog.refresh_plugin() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(!dialog.plugin.as_ref().unwrap().snapshot.errors.is_empty());
}

#[test]
fn plugin_dialog_worker_failure_is_terminal_and_visible() {
    let dir = tempfile::tempdir().unwrap();
    let mut dialog = Dialog::plugins(
        dir.path().join("missing"),
        PluginCommand::Browse("errors".into()),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !dialog.refresh_plugin() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(!dialog.plugin.as_ref().unwrap().snapshot.busy);
    assert!(!dialog.plugin.as_ref().unwrap().snapshot.errors.is_empty());
    assert!(dialog.stack[0].body.len() > 0);
    let (tx, rx) = mpsc::channel();
    drop(tx);
    let state = dialog.plugin.as_mut().unwrap();
    state.pending = Some(rx);
    state.snapshot.busy = true;
    assert!(dialog.refresh_plugin());
    assert!(
        dialog
            .plugin
            .as_ref()
            .unwrap()
            .snapshot
            .errors
            .iter()
            .any(|e| e.contains("without a result"))
    );
}

#[test]
fn plugin_dialog_all_routes_fit_tiny_unicode_terminals() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut dialog = populated();
    dialog.plugin.as_mut().unwrap().snapshot.errors = vec!["界\u{1b}[2Jfailure\nnext".repeat(20)];
    for route in [
        Route::Plugin("errors".into()),
        Route::Plugin("installed".into()),
        Route::Plugin("discover".into()),
        Route::PluginAddMarketplace,
        Route::PluginConfirm(vec!["uninstall".into(), "界".repeat(100)]),
    ] {
        dialog.stack = vec![dialog.build(&route)];
        for (width, height) in [(1, 1), (2, 2), (4, 3), (12, 5), (40, 12), (90, 20)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| dialog.render(frame, frame.area()))
                .unwrap();
            for cell in terminal.backend().buffer().content.iter() {
                assert!(!cell.symbol().chars().any(|c| c.is_control()));
            }
        }
    }
}

#[test]
fn plugin_dialog_errors_scroll_to_later_diagnostics_in_short_frames() {
    use ratatui::{Terminal, backend::TestBackend};
    for height in [4, 8, 12] {
        let mut dialog = populated();
        dialog.plugin.as_mut().unwrap().snapshot.errors = (0..20)
            .map(|i| format!("diagnostic {i:02} missing dependency"))
            .collect();
        dialog.stack = vec![dialog.build(&Route::Plugin("errors".into()))];
        for (key, expected) in [
            (KeyCode::End, "diagnostic 19"),
            (KeyCode::Home, "diagnostic 00"),
            (KeyCode::PageDown, "diagnostic 10"),
            (KeyCode::Up, "diagnostic 09"),
            (KeyCode::Down, "diagnostic 10"),
            (KeyCode::PageUp, "diagnostic 00"),
        ] {
            dialog.handle_key(key, KeyModifiers::NONE);
            let mut terminal = Terminal::new(TestBackend::new(70, height)).unwrap();
            terminal
                .draw(|frame| dialog.render(frame, frame.area()))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains(expected), "{key:?} at {height} rows: {text}");
        }
        dialog.handle_key(KeyCode::End, KeyModifiers::NONE);
        let (tx, rx) = mpsc::channel();
        let state = dialog.plugin.as_mut().unwrap();
        let mut next = state.snapshot.clone();
        next.errors = vec!["replacement diagnostic".into()];
        state.pending = Some(rx);
        tx.send(next).unwrap();
        assert!(dialog.refresh_plugin());
        let mut terminal = Terminal::new(TestBackend::new(70, height)).unwrap();
        terminal
            .draw(|frame| dialog.render(frame, frame.area()))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("replacement diagnostic"), "{text}");
    }
}
