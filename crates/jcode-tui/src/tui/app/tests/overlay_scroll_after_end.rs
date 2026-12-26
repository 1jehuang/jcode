#[test]
fn help_and_changelog_scroll_back_up_after_end() {
    with_temp_jcode_home(|| {
        let _render_lock = scroll_render_test_lock();
        let fields: [fn(&mut App) -> &mut Option<usize>; 2] =
            [|app| &mut app.help_scroll, |app| &mut app.changelog_scroll];
        for field in fields {
            let mut app = create_test_app();
            *field(&mut app) = Some(0);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 12))
                    .expect("terminal");
            render_and_snap(&app, &mut terminal);

            app.handle_key(KeyCode::End, KeyModifiers::empty()).unwrap();
            render_and_snap(&app, &mut terminal);
            app.handle_key(KeyCode::Up, KeyModifiers::empty()).unwrap();
            let after_key = field(&mut app).expect("overlay stays open");
            assert!(after_key < 10_000, "{after_key}");

            app.handle_key(KeyCode::End, KeyModifiers::empty()).unwrap();
            render_and_snap(&app, &mut terminal);
            app.apply_mouse_scroll_step(
                if app.help_scroll.is_some() {
                    MouseScrollTarget::HelpOverlay
                } else {
                    MouseScrollTarget::ChangelogOverlay
                },
                -1,
            );
            let after_wheel = field(&mut app).expect("overlay stays open");
            assert_eq!(after_wheel, after_key);
        }
    });
}
