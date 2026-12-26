#[test]
fn issue_998_connected_station_routes_model_status_overlay_keys() {
    let mut app = create_test_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    app.model_status_scroll = Some(0);

    rt.block_on(app.handle_remote_key(KeyCode::PageDown, KeyModifiers::empty(), &mut remote))
        .unwrap();
    assert_eq!(app.model_status_scroll, Some(20));

    rt.block_on(app.handle_remote_key(KeyCode::Esc, KeyModifiers::empty(), &mut remote))
        .unwrap();
    assert_eq!(app.model_status_scroll, None);
}

#[test]
fn issue_998_disconnected_station_routes_model_status_overlay_keys() {
    let mut app = create_test_app();
    app.model_status_scroll = Some(0);

    super::remote::handle_disconnected_key(&mut app, KeyCode::PageDown, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.model_status_scroll, Some(20));

    super::remote::handle_disconnected_key(&mut app, KeyCode::Char('q'), KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.model_status_scroll, None);
}

#[test]
fn model_status_overlay_end_shows_the_last_rows_and_scrolls_back_up() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.model_status_content = (0..50)
        .map(|row| format!("row {row}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.model_status_scroll = Some(0);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 12)).expect("terminal");
    render_and_snap(&app, &mut terminal);

    app.handle_key(KeyCode::End, KeyModifiers::empty()).unwrap();
    let end = render_and_snap(&app, &mut terminal);
    assert!(
        end.contains("row 49") && end.contains("q/Esc close"),
        "{end}"
    );

    app.handle_key(KeyCode::Up, KeyModifiers::empty()).unwrap();
    let up = render_and_snap(&app, &mut terminal);
    assert!(up.contains("row 41") && !up.contains("q/Esc close"), "{up}");

    app.handle_key(KeyCode::End, KeyModifiers::empty()).unwrap();
    render_and_snap(&app, &mut terminal);
    app.apply_mouse_scroll_step(super::MouseScrollTarget::ModelStatusOverlay, -1);
    assert_eq!(render_and_snap(&app, &mut terminal), up);
}
