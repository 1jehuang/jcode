fn seed_stale_clear_usage(app: &mut App) {
    app.streaming.streaming_input_tokens = 40_000;
    app.streaming.streaming_output_tokens = 2_000;
    app.streaming.streaming_cache_read_tokens = Some(30_000);
    app.streaming.streaming_cache_creation_tokens = Some(5_000);
    app.streaming.streaming_context_stale = true;
    app.streaming.streaming_usage_call_reset_pending = true;
    app.kv_cache.current_api_usage_recorded = true;
}

fn assert_clear_usage_reset(app: &App) {
    assert_eq!(app.current_stream_context_tokens(), None);
    assert_eq!(app.streaming.streaming_input_tokens, 0);
    assert_eq!(app.streaming.streaming_output_tokens, 0);
    assert_eq!(app.streaming.streaming_cache_read_tokens, None);
    assert_eq!(app.streaming.streaming_cache_creation_tokens, None);
    assert!(!app.streaming.streaming_context_stale);
    assert!(!app.streaming.streaming_usage_call_reset_pending);
    assert!(!app.kv_cache.current_api_usage_recorded);
}

fn seed_stale_clear_image(app: &mut App) -> u64 {
    app.remote_side_pane_images = vec![crate::session::RenderedImage {
        history_message_index: None,
        media_type: "image/png".to_string(),
        data: "stale-image".to_string(),
        label: Some("stale.png".to_string()),
        source: crate::session::RenderedImageSource::UserInput,
        anchor: None,
    }];
    let _ = crate::tui::TuiState::side_pane_images_signature(app);
    app.expanded_images_version
}

fn assert_clear_image_reset(app: &App, previous_version: u64) {
    assert!(app.remote_side_pane_images.is_empty());
    assert_eq!(app.side_pane_images_signature_cache.get(), None);
    assert!(app.expanded_images.is_empty());
    assert_eq!(
        app.expanded_images_version,
        previous_version.wrapping_add(1)
    );
}

#[test]
fn local_clear_resets_provider_reported_context_usage() {
    let mut app = create_test_app();
    seed_stale_clear_usage(&mut app);
    seed_stale_clear_swarm_plan(&mut app);
    let image_version = seed_stale_clear_image(&mut app);

    assert!(super::commands::handle_session_command(&mut app, "/clear"));

    assert_clear_usage_reset(&app);
    assert_clear_swarm_plan_reset(&app);
    assert_clear_image_reset(&app, image_version);
}

#[test]
fn remote_clear_resets_provider_reported_context_usage() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();
    app.is_remote = true;
    seed_stale_clear_usage(&mut app);
    seed_stale_clear_swarm_plan(&mut app);
    let image_version = seed_stale_clear_image(&mut app);
    app.input = "/clear".to_string();
    app.cursor_pos = app.input.len();

    rt.block_on(app.handle_remote_key(KeyCode::Enter, KeyModifiers::empty(), &mut remote))
        .expect("remote /clear should succeed");

    assert_clear_usage_reset(&app);
    assert_clear_swarm_plan_reset(&app);
    assert_clear_image_reset(&app, image_version);
}

fn seed_stale_clear_swarm_plan(app: &mut App) {
    app.swarm_plan_items = vec![crate::plan::PlanItem {
        content: "old session task".to_string(),
        status: "queued".to_string(),
        priority: "high".to_string(),
        id: "old-task".to_string(),
        subsystem: None,
        file_scope: Vec::new(),
        blocked_by: Vec::new(),
        assigned_to: None,
    }];
    app.swarm_plan_version = Some(19);
    app.swarm_plan_swarm_id = Some("old-swarm".to_string());
}

fn assert_clear_swarm_plan_reset(app: &App) {
    assert!(app.swarm_plan_items.is_empty());
    assert_eq!(app.swarm_plan_version, None);
    assert_eq!(app.swarm_plan_swarm_id, None);
}

#[test]
fn theme_switch_drops_color_baking_render_caches() {
    // Prepared chat bodies bake theme-specific colors, and the streaming
    // renderer keeps the in-flight reply. Switching themes used to leave
    // both on screen in the old theme until the transcript changed
    // (Greptile round 4). Fill both caches, run `/theme dark`, and require a
    // full rebuild.
    let mut app = create_test_app();
    app.display_messages
        .push(crate::tui::DisplayMessage::user("hello".to_string()));
    app.bump_display_messages_version_no_stats();
    // Seed the streaming renderer so the test proves the reset drops a real
    // held prefix (an untouched renderer trivially reads zero).
    app.streaming.streaming_text = "# streaming reply\n\nbody text".to_string();
    app.streaming_md_renderer
        .borrow_mut()
        .update(&app.streaming.streaming_text);
    let before_streaming = app.streaming_md_renderer.borrow().stable_prefix();
    assert!(
        before_streaming.1 > 0,
        "renderer must hold a prefix before the switch"
    );
    let _render_lock = crate::tui::ui::render_state_test_lock();
    // Tests bypass the prep caches by default for determinism; opt in so the
    // body/full-prep caches actually populate and the clear has something to
    // clear.
    crate::tui::ui::prepare::set_prep_cache_enabled_for_tests(true);
    let _ = crate::tui::ui::prepare::prepare_messages(&app, 100, 30);
    crate::tui::ui::prepare::set_prep_cache_enabled_for_tests(false);
    assert!(
        !crate::tui::ui::idle_render_caches_empty(),
        "caches must be populated before the switch for the clear to mean anything"
    );

    assert!(super::commands_dispatch::dispatch_local_command(
        &mut app,
        "/theme dark"
    ));

    assert!(
        crate::tui::ui::idle_render_caches_empty(),
        "body/full-prep caches and the last chat frame must not survive a theme switch"
    );
    let after_streaming = app.streaming_md_renderer.borrow().stable_prefix();
    assert_eq!(
        after_streaming.1, 0,
        "streaming renderer prefix must be dropped so the reply re-renders in the new theme"
    );
}

#[test]
fn theme_switch_keeps_inline_image_payloads() {
    // Images are not a color bake: attached clients draw them from the
    // retained payloads, so a theme switch must leave them in place
    // (Greptile round 5).
    // `/theme dark` replaces the global theme and palette, so hold the
    // shared render lock and put the globals back before releasing it
    // (Greptile round 6).
    let _render_lock = crate::tui::ui::render_state_test_lock();
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            jcode_tui_style::set_palette(jcode_tui_style::Palette::default());
            let _ = jcode_tui_style::theme::set_theme("system", None);
            jcode_tui_style::theme_mode::set_theme_mode(jcode_tui_style::ThemeMode::Dark);
        }
    }
    let _restore = Restore;
    let mut app = create_test_app();
    app.remote_side_pane_images = vec![crate::session::RenderedImage {
        history_message_index: None,
        media_type: "image/png".to_string(),
        data: "image-data".to_string(),
        label: Some("screenshot.png".to_string()),
        source: crate::session::RenderedImageSource::ToolResult {
            tool_name: "read".to_string(),
        },
        anchor: None,
    }];

    assert!(super::commands_dispatch::dispatch_local_command(
        &mut app,
        "/theme dark"
    ));

    assert_eq!(
        app.remote_side_pane_images.len(),
        1,
        "theme switch must not drop inline image payloads"
    );
}
