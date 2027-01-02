use super::*;
use crate::plugin::{PluginManager, PluginScope};

fn fixture(check: impl FnOnce(&std::path::Path, &PluginManager, std::path::PathBuf)) {
    with_temp_jcode_home(|| {
        let _env = EnvRestoreGuard::capture(["JCODE_GLOBAL_HOME"]);
        let home = std::path::PathBuf::from(jcode_env::var_os("JCODE_HOME").unwrap());
        crate::env::set_var("JCODE_GLOBAL_HOME", &home);
        let project = home.join("project");
        let market = home.join("market");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(market.join("demo/.claude-plugin")).unwrap();
        std::fs::write(
            market.join(".claude-plugin/marketplace.json"),
            r#"{"name":"fixture","plugins":[{"name":"demo","source":"./demo"}]}"#,
        )
        .unwrap();
        std::fs::write(
            market.join("demo/.claude-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.0.0"}"#,
        )
        .unwrap();
        let manager = PluginManager::new(home.clone(), project.clone());
        check(&market, &manager, project);
    });
}

#[test]
fn plugin_registry_dialog_actual_input_stays_responsive_and_keeps_transaction_after_close() {
    fixture(|market, manager, project| {
        manager.add_marketplace(market.to_str().unwrap()).unwrap();
        manager.install("demo@fixture", PluginScope::User).unwrap();
        let home = std::path::PathBuf::from(jcode_env::var_os("JCODE_HOME").unwrap());
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(home.join("plugin-catalogs/registry.lock"))
            .unwrap();
        lock.lock().unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        let unlocked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = unlocked.clone();
        let rescue = std::thread::spawn(move || {
            let _ = wait.recv_timeout(Duration::from_secs(2));
            observed.store(true, std::sync::atomic::Ordering::SeqCst);
            drop(lock);
        });
        let mut app = create_test_app();
        app.is_remote = false;
        app.session.working_dir = Some(project.to_string_lossy().into());
        app.input = "/plugin install demo@fixture --scope project".into();
        app.submit_input();
        assert!(
            !unlocked.load(std::sync::atomic::Ordering::SeqCst),
            "input waited for the registry lock"
        );
        assert!(app.dialog.is_some());
        assert!(!app.should_quit);
        assert!(
            manager
                .list()
                .unwrap()
                .iter()
                .all(|r| r.scope == PluginScope::User)
        );
        app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.dialog.is_none());
        release.send(()).unwrap();
        rescue.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            let rows = manager.list().unwrap();
            if rows.iter().any(|r| r.scope == PluginScope::Project) {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(manager.list().unwrap().len(), 2);
        assert!(manager.list().unwrap().iter().all(|r| r.enabled));
    });
}

#[test]
fn plugin_registry_dialog_browse_is_inert_and_actual_frame_is_interactive() {
    fixture(|_, _, project| {
        let _render = crate::tui::ui::render_state_test_lock();
        let mut app = create_test_app();
        app.is_remote = false;
        app.onboarding_startup_checked = true;
        app.session.working_dir = Some(project.to_string_lossy().into());
        assert!(!app.handle_plugin_command("/pluginatic"));
        app.input = "/plugin".into();
        app.submit_input();
        assert!(app.dialog.is_some());
        let deadline = Instant::now() + Duration::from_secs(3);
        while !app.refresh_tasks_dialog() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        app.queued_messages.push("queued-after-dialog".into());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 25)).unwrap();
        let screen = render_and_snap(&app, &mut terminal);
        assert!(screen.contains("Plugins"), "{screen}");
        assert!(screen.contains("No plugins discovered"), "{screen}");
        assert!(screen.contains("queued-after-dialog"), "{screen}");
        app.handle_key(KeyCode::Right, KeyModifiers::NONE).unwrap();
        app.handle_key(KeyCode::Char('Z'), KeyModifiers::SHIFT)
            .unwrap();
        app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.dialog.is_some());
        app.handle_key(KeyCode::Esc, KeyModifiers::NONE).unwrap();
        assert!(app.dialog.is_none());
        assert_eq!(app.queued_messages, ["queued-after-dialog"]);
        let home = std::path::PathBuf::from(jcode_env::var_os("JCODE_HOME").unwrap());
        assert!(
            !home.join("plugin-catalogs").exists(),
            "browse must not install a suggested source"
        );
    });
}

#[test]
fn plugin_registry_dialog_actual_local_and_remote_intake_preserves_images() {
    fixture(|_, _, project| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for mode in 0..3 {
            let mut app = create_test_app();
            app.is_remote = mode != 0;
            app.onboarding_startup_checked = true;
            app.session.working_dir = Some(project.to_string_lossy().into());
            app.input = "/plugin installed".into();
            app.cursor_pos = app.input.len();
            app.pending_images = vec![("image/png".into(), "private-image".into())];
            let images = app.pending_images.clone();
            let draft = app.input.clone();
            if mode == 1 {
                runtime.block_on(async {
                    let mut remote = crate::tui::backend::RemoteConnection::dummy();
                    remote.mark_history_loaded();
                    app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                        .await
                        .unwrap();
                });
            } else if mode == 2 {
                runtime.block_on(async {
                    super::super::remote::handle_disconnected_key(
                        &mut app,
                        KeyCode::Enter,
                        KeyModifiers::NONE,
                    )
                    .unwrap();
                });
            } else {
                app.submit_input();
            }
            assert!(app.dialog.is_none());
            assert_eq!(app.pending_images, images);
            assert_eq!(app.input, draft);
        }
    });
}

#[test]
fn plugin_registry_dialog_ssh_never_reads_or_mutates_laptop_registry() {
    if super::super::commands_dispatch::ssh_test_runs_in_child(
        "plugin_registry_dialog_ssh_never_reads_or_mutates_laptop_registry",
    ) {
        return;
    }
    crate::env::set_var(
        "JCODE_GLOBAL_HOME",
        jcode_env::var_os("JCODE_HOME").unwrap(),
    );
    fixture(|market, manager, project| {
        manager.add_marketplace(market.to_str().unwrap()).unwrap();
        let home = std::path::PathBuf::from(jcode_env::var_os("JCODE_HOME").unwrap());
        let registry = home.join("plugin-catalogs/registry.json");
        let before = std::fs::read(&registry).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for connected in [false, true] {
            let mut app = create_test_app();
            app.is_remote = true;
            app.onboarding_startup_checked = true;
            app.session.working_dir = Some(project.to_string_lossy().into());
            app.input = "/plugin install demo@fixture".into();
            app.cursor_pos = app.input.len();
            if connected {
                rt.block_on(async {
                    use tokio::io::AsyncReadExt;
                    let mut remote = crate::tui::backend::RemoteConnection::dummy();
                    remote.mark_history_loaded();
                    let mut peer = remote.take_dummy_peer().unwrap();
                    app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                        .await
                        .unwrap();
                    drop(remote);
                    let mut wire = Vec::new();
                    tokio::time::timeout(Duration::from_secs(2), peer.read_to_end(&mut wire))
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(
                        wire.is_empty(),
                        "plugin management must not become an agent prompt"
                    );
                });
            } else {
                app.submit_input();
            }
            assert!(app.dialog.is_none());
            assert_eq!(std::fs::read(&registry).unwrap(), before);
            assert!(app.display_messages.iter().any(|m| {
                m.content
                    .contains("Plugin management is unavailable in SSH mode")
            }));
        }
    });
}

#[test]
fn plugin_registry_dialog_keyboard_toggle_keeps_the_selected_installation_scope() {
    fixture(|market, manager, project| {
        manager.add_marketplace(market.to_str().unwrap()).unwrap();
        for scope in [PluginScope::User, PluginScope::Project] {
            manager.install("demo@fixture", scope).unwrap();
        }
        let mut app = create_test_app();
        app.is_remote = false;
        app.onboarding_startup_checked = true;
        app.session.working_dir = Some(project.to_string_lossy().into());
        app.input = "/plugin installed".into();
        app.submit_input();
        for phase in 0..2 {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !app.refresh_tasks_dialog() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            if phase == 0 {
                app.handle_key(KeyCode::End, KeyModifiers::NONE).unwrap();
                app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
                app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
            }
        }
        let rows = manager.list().unwrap();
        assert!(
            rows.iter()
                .find(|r| r.scope == PluginScope::User)
                .unwrap()
                .enabled
        );
        assert!(
            !rows
                .iter()
                .find(|r| r.scope == PluginScope::Project)
                .unwrap()
                .enabled
        );
    });
}

#[test]
fn plugin_registry_dialog_actual_paste_populates_only_marketplace_source() {
    fixture(|market, manager, project| {
        let _render = crate::tui::ui::render_state_test_lock();
        let source = market.with_file_name("market with spaces 界");
        std::fs::rename(market, &source).unwrap();
        let mut app = create_test_app();
        app.is_remote = false;
        app.onboarding_startup_checked = true;
        app.session.working_dir = Some(project.to_string_lossy().into());
        assert!(app.handle_plugin_command("/plugin marketplaces"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !app.refresh_tasks_dialog() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        app.handle_key(KeyCode::End, KeyModifiers::NONE).unwrap();
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        app.input = "preserved composer".into();
        app.cursor_pos = app.input.len();
        for invalid in ["first\nsecond", "\u{1b}[2Jsource"] {
            app.handle_paste(invalid.into());
            assert!(app.dialog.is_some());
            assert_eq!(app.input, "preserved composer");
            assert!(manager.list_marketplaces().unwrap().is_empty());
        }
        app.handle_paste(format!("{}\r\n", source.display()));
        assert!(app.dialog.is_some(), "pasting source closed its entry page");
        assert_eq!(app.input, "preserved composer");
        assert!(manager.list_marketplaces().unwrap().is_empty());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(240, 24)).unwrap();
        let screen = render_and_snap(&app, &mut terminal);
        assert!(screen.contains("Add marketplace"), "{screen}");
        assert!(screen.contains(source.to_str().unwrap()), "{screen}");
        app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !app.refresh_tasks_dialog() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(manager.list_marketplaces().unwrap()[0].name, "fixture");
        assert_eq!(app.input, "preserved composer");
        app.handle_paste(" chat text".into());
        assert!(app.dialog.is_none());
        assert_eq!(app.input, "preserved composer chat text");
    });
}

#[test]
fn plugin_registry_dialog_relative_marketplace_uses_session_directory() {
    for source in [
        "./catalog with spaces 界",
        "catalog with spaces 界/.claude-plugin/marketplace.json",
        "../market",
    ] {
        fixture(|market, manager, project| {
            let cwd = std::env::current_dir().unwrap();
            let catalog = project.join("catalog with spaces 界");
            if source != "../market" {
                std::fs::rename(market, &catalog).unwrap();
            }
            assert!(!cwd.join(source).exists());
            let expected = project.join(source).canonicalize().unwrap();
            let mut app = create_test_app();
            app.is_remote = false;
            app.session.working_dir = Some(project.to_string_lossy().into());
            assert!(app.handle_plugin_command("/plugin marketplaces"));
            let deadline = Instant::now() + Duration::from_secs(3);
            while !app.refresh_tasks_dialog() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            app.handle_key(KeyCode::End, KeyModifiers::NONE).unwrap();
            app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
            app.input = "preserved composer".into();
            app.handle_paste(source.into());
            app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !app.refresh_tasks_dialog() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            let rows = manager.list_marketplaces().unwrap();
            assert_eq!(
                rows.len(),
                1,
                "session-relative source {source} was not added"
            );
            assert_eq!(rows[0].name, "fixture");
            assert_eq!(std::path::PathBuf::from(&rows[0].source), expected);
            assert_eq!(app.input, "preserved composer");
            assert_eq!(std::env::current_dir().unwrap(), cwd);
        });
    }
}
