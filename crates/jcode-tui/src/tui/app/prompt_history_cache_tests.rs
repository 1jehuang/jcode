use super::*;

#[test]
fn prompt_history_inactive_cache_bounds_large_and_empty_sessions() {
    let mut app = super::super::tests::create_test_app();
    for index in 0..12 {
        app.activate_prompt_history(&format!("large-{index}"));
        app.persisted_prompt_history = Some(vec!["x".repeat(8 * 1024 * 1024)]);
    }
    let cached = &app.prompt_history_scope.sessions;
    let bytes: usize = cached
        .values()
        .map(|history| {
            history.capacity() * std::mem::size_of::<String>()
                + history.iter().map(String::capacity).sum::<usize>()
        })
        .sum();
    assert!(bytes <= MAX_PERSISTED_BYTES, "cached {bytes} bytes");
    for index in 0..100 {
        app.activate_prompt_history(&format!("empty-{index}"));
    }
    assert!(app.prompt_history_scope.sessions.len() <= 8);
}

#[test]
fn prompt_history_cached_target_survives_cache_eviction() {
    let mut app = super::super::tests::create_test_app();
    app.activate_prompt_history("target");
    app.persisted_prompt_history = Some(vec!["target prompt".to_string()]);
    app.activate_prompt_history("cold");
    app.persisted_prompt_history = Some(vec!["x".repeat(16 * 1024 * 1024)]);
    app.activate_prompt_history("source");
    app.persisted_prompt_history = Some(vec!["y".repeat(16 * 1024 * 1024)]);
    app.input = "unsent draft".to_string();
    app.cursor_pos = 6;
    app.activate_prompt_history("target");
    assert_eq!(
        app.persisted_prompt_history.as_ref().unwrap(),
        &["target prompt"]
    );
    assert_eq!((&*app.input, app.cursor_pos), ("unsent draft", 6));
    assert!(app.prompt_history_scope.sessions.len() <= 1);
}
