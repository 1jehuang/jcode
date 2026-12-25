use super::*;
use crate::protocol::{Request, ServerEvent};
use crate::tui::backend::RemoteConnection;
use tokio::io::AsyncReadExt;

fn with_policy(
    configured: bool,
    resume: bool,
    resuming: bool,
    fast: bool,
    check: impl FnOnce(App, String),
) {
    with_temp_jcode_home(|| {
        let _restore = EnvRestoreGuard::capture([
            "JCODE_GLOBAL_HOME",
            "JCODE_RESUMING",
            "JCODE_RELOAD_FAST_START",
            "JCODE_AUTO_RELOAD_LOOP_GUARD",
            "JCODE_ALLOW_SERVER_VERSION_MISMATCH",
        ]);
        crate::env::set_var("JCODE_GLOBAL_HOME", jcode_env::var_os("JCODE_HOME").unwrap());
        crate::env::remove_var("JCODE_AUTO_RELOAD_LOOP_GUARD");
        crate::env::remove_var("JCODE_ALLOW_SERVER_VERSION_MISMATCH");
        for (name, enabled) in [
            ("JCODE_RESUMING", resuming),
            ("JCODE_RELOAD_FAST_START", fast),
        ] {
            if enabled {
                crate::env::set_var(name, "1");
            } else {
                crate::env::remove_var(name);
            }
        }
        let mut config = crate::config::Config::load();
        config.display.auto_server_reload = configured;
        config.save().unwrap();
        let mut session = crate::session::Session::create(None, None);
        session.save().unwrap();
        let app = App::new_for_remote_with_options(resume.then(|| session.id.clone()), false);
        check(app, session.id);
        assert_eq!(
            crate::config::Config::load().display.auto_server_reload,
            configured,
            "client policy must not rewrite global preferences"
        );
    });
}

fn update_history(session_id: &str) -> ServerEvent {
    serde_json::from_value(serde_json::json!({
        "type":"history", "id":42, "session_id":session_id,
        "messages":[], "mcp_servers":[], "skills":[], "server_has_update":true,
        // A dev build avoids release-channel repair side effects even on RED.
        "server_version":"v0.1.0-dev (handoff-fixture)", "server_name":"test-daemon"
    }))
    .unwrap()
}

#[test]
fn client_reload_policy_constructor_captures_handoff_without_changing_config() {
    for configured in [false, true] {
        for resume in [false, true] {
            for (resuming, fast) in [(false, false), (true, false), (false, true), (true, true)] {
                with_policy(configured, resume, resuming, fast, |app, _| {
                    let expected = configured && !(resume && fast);
                    assert_eq!(
                        app.auto_server_reload, expected,
                        "configured={configured}, resume={resume}, resuming={resuming}, fast={fast}"
                    );
                    assert!(jcode_env::var_os("JCODE_RELOAD_FAST_START").is_none());
                });
            }
        }
    }
}

#[test]
fn client_reload_policy_disabled_applies_history_across_reconnects() {
    with_policy(false, true, false, false, |mut app, session_id| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        for _ in 0..2 {
            let mut remote = RemoteConnection::dummy();
            app.handle_server_event(update_history(&session_id), &mut remote);
            assert!(
                remote.has_loaded_history(),
                "disabled reload must not defer authoritative history"
            );
            assert_eq!(app.remote_session_id.as_deref(), Some(session_id.as_str()));
            assert!(
                !app.pending_server_reload,
                "late update queue must also respect policy"
            );
            assert_eq!(app.server_auto_reload_attempts, 0);
        }
    });
}

#[test]
fn client_reload_policy_ordinary_startup_and_resume_keep_reload_deferral() {
    for resume in [false, true] {
        // self-dev sets RESUMING for ordinary --resume, without a handoff.
        for resuming in [false, true] {
            with_policy(true, resume, resuming, false, |mut app, session_id| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let _runtime = runtime.enter();
                let mut remote = RemoteConnection::dummy();
                app.handle_server_event(update_history(&session_id), &mut remote);
                assert!(!remote.has_loaded_history());
                assert!(app.pending_server_reload);
                assert_eq!(
                    app.pending_reload_session_id.as_deref(),
                    Some(session_id.as_str())
                );
            });
        }
    }
}

#[test]
fn client_reload_policy_pending_disabled_reload_writes_nothing_and_reports_client_policy() {
    with_policy(true, true, true, true, |mut app, _| {
        app.auto_server_reload = false;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            for loaded in [false, true] {
                let mut remote = RemoteConnection::dummy();
                if loaded {
                    remote.mark_history_loaded();
                }
                let mut peer = remote.take_dummy_peer().unwrap();
                app.pending_server_reload = true;
                super::super::remote::process_remote_followups(&mut app, &mut remote).await;
                assert!(!app.pending_server_reload);
                assert_eq!(app.server_auto_reload_attempts, 0);
                drop(remote);
                let mut bytes = Vec::new();
                tokio::time::timeout(Duration::from_secs(2), peer.read_to_end(&mut bytes))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(bytes.is_empty(), "{bytes:?}");
                let notice = &app.display_messages.last().unwrap().content;
                assert!(notice.contains("disabled for this client"), "{notice}");
                assert!(
                    !notice.contains("display.auto_server_reload = false"),
                    "the configured preference is still true"
                );
            }
        });
    });
}

#[test]
fn client_reload_policy_manual_reload_still_sends_forced_request() {
    with_policy(true, true, true, false, |mut app, _| {
        app.auto_server_reload = false;
        app.onboarding_startup_checked = true;
        app.remote_server_has_update = Some(true);
        app.client_binary_mtime = None;
        app.input = "/reload".into();
        app.cursor_pos = app.input.len();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut remote = RemoteConnection::dummy();
            remote.mark_history_loaded();
            let mut peer = remote.take_dummy_peer().unwrap();
            app.handle_remote_key(KeyCode::Enter, KeyModifiers::NONE, &mut remote)
                .await
                .unwrap();
            drop(remote);
            let mut bytes = Vec::new();
            tokio::time::timeout(Duration::from_secs(2), peer.read_to_end(&mut bytes))
                .await
                .unwrap()
                .unwrap();
            let requests: Vec<Request> = String::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(requests.len(), 1);
            assert!(matches!(requests[0], Request::Reload { force: true, .. }));
            assert!(!app.auto_server_reload);
            assert!(!app.should_quit);
        });
    });
}
