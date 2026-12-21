#[test]
fn show_tps_config_hides_streaming_tps_from_status_footer_and_info_panel() {
    with_temp_jcode_home(|| {
        assert!(crate::config::config().display.show_tps);
        let mut app = create_test_app();
        app.is_processing = true;
        app.status = ProcessingStatus::Streaming;
        app.streaming.streaming_input_tokens = 210_000;
        app.streaming.streaming_output_tokens = 440;
        app.streaming.streaming_tps_collect_output = true;
        app.streaming.streaming_total_output_tokens = 440;
        app.streaming.streaming_tps_observed_output_tokens = 440;
        app.streaming.streaming_tps_observed_elapsed = Duration::from_secs(220);

        assert!(app.compute_streaming_tps().is_some());
        assert!(
            app.build_turn_footer(Some(316.1))
                .is_some_and(|footer| footer.contains(" tps"))
        );
        assert!(
            crate::tui::TuiState::info_widget_data(&app)
                .tokens_per_second
                .is_some()
        );
        assert!(crate::tui::TuiState::output_tps(&app).is_some());

        let path = crate::config::Config::path().expect("config path");
        std::fs::write(&path, "[display]\nshow_tps = false\n").expect("write config");
        crate::config::invalidate_config_cache();
        assert!(!crate::config::config().display.show_tps);

        assert!(app.compute_streaming_tps().is_none());
        let footer = app
            .build_turn_footer(Some(316.1))
            .expect("footer still includes tokens and duration");
        assert!(!footer.contains("tps"), "unexpected footer: {footer}");
        let info = crate::tui::TuiState::info_widget_data(&app);
        assert_eq!(info.tokens_per_second, None);
        assert!(
            info.usage_info
                .as_ref()
                .is_none_or(|usage| usage.output_tps.is_none())
        );
        assert!(crate::tui::TuiState::output_tps(&app).is_none());
    });
}
