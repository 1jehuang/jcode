use super::create_test_app;

#[test]
fn hosted_composer_only_hints_on_idle_live_edits() {
    use super::super::{App, Event, KeyCode, KeyEvent, KeyModifiers, RemoteConnection};
    use ratatui::{Terminal, backend::TestBackend};

    async fn edit(app: &mut App, remote: &mut RemoteConnection, event: Event) {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        super::super::apply_terminal_event(app, &mut terminal, remote, Some(Ok(event)))
            .await
            .unwrap();
    }

    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = crate::env::EnvVarGuard::set("JCODE_HOME", home.path());
    let mut app = create_test_app();
    app.is_remote = true;
    app.is_replay = false;
    app.remote_session_id = Some("hosted".into());
    app.remote_provider_name = Some("serverless".into());
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        for event in [key(KeyCode::Char('x')), Event::Paste("draft".into())] {
            let mut remote = RemoteConnection::dummy();
            remote.set_session_id("hosted".into());
            remote.note_server_capabilities(&[crate::protocol::CLIENT_FOCUS_CAPABILITY.into()]);
            remote.sync_focus(true, false).await;
            let next = remote.next_request_id_for_test();
            edit(&mut app, &mut remote, event.clone()).await;
            remote.mark_history_loaded();
            remote.expire_composer_focus_for_test();
            app.remote_session_facts_provisional = true;
            edit(&mut app, &mut remote, event.clone()).await;
            app.remote_session_facts_provisional = false;
            app.is_processing = true;
            edit(&mut app, &mut remote, event.clone()).await;
            app.is_processing = false;
            app.remote_model_switch_in_flight = true;
            edit(&mut app, &mut remote, event.clone()).await;
            app.remote_model_switch_in_flight = false;
            app.remote_provider_name = Some("openai".into());
            edit(&mut app, &mut remote, event.clone()).await;
            app.remote_provider_name = Some("serverless".into());
            app.remote_session_id = Some("other".into());
            edit(&mut app, &mut remote, event.clone()).await;
            app.remote_session_id = Some("hosted".into());
            edit(&mut app, &mut remote, key(KeyCode::Delete)).await;
            assert_eq!(remote.next_request_id_for_test(), next);

            edit(&mut app, &mut remote, event).await;
            assert_eq!(remote.next_request_id_for_test(), next + 1);
        }
    });
}

#[test]
fn idle_donut_pauses_while_unfocused() {
    let mut app = create_test_app();

    // Whether the donut runs while focused depends on the machine's perf tier
    // and `display.idle_animation` config, so we do not assert the focused case
    // absolutely. We only assert the invariant that matters for the swarm CPU
    // regression: it must never run while the terminal is unfocused.
    let redraw = app.set_client_focused(false);
    assert!(
        !redraw,
        "losing focus should not request an immediate redraw"
    );
    assert!(!app.client_focused());
    assert!(
        !crate::tui::idle_donut_active(&app),
        "idle animation must pause while the terminal is unfocused"
    );

    // Regaining focus requests a differential redraw so the window catches up
    // without clearing and retransmitting every terminal cell.
    app.force_full_redraw = false;
    let redraw = app.set_client_focused(true);
    assert!(redraw, "regaining focus should request a redraw");
    assert!(app.client_focused());
    assert!(
        !app.force_full_redraw,
        "focus changes must not force an expensive full-terminal repaint"
    );
}

#[test]
fn unfocused_redraw_warranted_tracks_live_activity() {
    let mut app = create_test_app();
    // `unfocused_redraw_warranted` is only consulted while unfocused, and the
    // decorative donut is force-disabled when unfocused, so evaluate it in that
    // state to mirror the run loop.
    app.set_client_focused(false);

    // Idle empty session: no live output to paint while unfocused.
    assert!(
        !app.unfocused_redraw_warranted(),
        "an idle unfocused session has nothing changing worth a full-rate redraw"
    );

    // A streaming/processing session keeps painting even while unfocused so a
    // visible-but-unfocused window in a tiling WM still shows live progress.
    app.is_processing = true;
    assert!(
        app.unfocused_redraw_warranted(),
        "a processing session should keep redrawing while unfocused"
    );
}

#[test]
fn client_interaction_restores_focus_so_scroll_redraws_at_full_rate() {
    // Regression for the intermittent "can't scroll" bug. If a FocusGained is
    // dropped (flaky under tiling WMs / multiplexers) the window can get stuck
    // as "unfocused idle", which the run loop throttles to ~1 Hz. Any terminal
    // input (key/mouse/scroll) is only delivered to the focused window, so it
    // must restore the focused state and full-rate redraws immediately.
    let mut app = create_test_app();

    // Simulate a stuck-unfocused window (FocusLost seen, FocusGained dropped).
    app.set_client_focused(false);
    assert!(!app.client_focused());
    assert!(
        !app.unfocused_redraw_warranted(),
        "an idle unfocused session is throttled to ~1 Hz redraws"
    );

    // A mouse-wheel / key event arrives: the terminal only routes input to the
    // focused window, so interacting proves focus and must restore it.
    app.note_client_interaction();
    assert!(
        app.client_focused(),
        "interaction must restore focus so scrolling repaints at full rate"
    );
}
