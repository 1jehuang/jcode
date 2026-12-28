use super::*;
use crate::tui::app::tests::create_test_app;

#[test]
fn remote_history_completion_waits_only_for_an_in_progress_frame_burst() {
    let mut app = create_test_app();
    app.set_client_focused(false);
    app.force_full_redraw = false;
    app.force_full_repaint = false;
    let at = Instant::now();
    let deadline =
        |elapsed| remote_redraw_deadline(&app, Some(at), Some(at), false, true, at + elapsed);
    assert_eq!(
        deadline(Duration::from_millis(2)),
        Some((at + EVENT_REDRAW_MIN_INTERVAL).into())
    );
    assert_eq!(deadline(EVENT_REDRAW_MIN_INTERVAL), None);
    assert_eq!(deadline(Duration::from_millis(40)), None);
}

#[test]
fn idle_dirty_frame_wakes_on_its_throttle_not_the_deep_idle_tick() {
    let mut app = create_test_app();
    app.set_client_focused(false);
    assert!(!app.unfocused_redraw_warranted());
    let at = Instant::now();
    let deadline = |app: &App, elapsed| {
        remote_redraw_deadline(app, Some(at), Some(at), false, false, at + elapsed)
    };
    // More idle chatter must neither draw early nor push the deadline back.
    for elapsed in [2, 40, 999] {
        assert_eq!(
            deadline(&app, Duration::from_millis(elapsed)),
            Some((at + Duration::from_secs(1)).into())
        );
    }
    assert_eq!(deadline(&app, Duration::from_secs(1)), None);
    app.is_processing = true;
    assert_eq!(deadline(&app, Duration::from_millis(40)), None);
    app.is_processing = false;
    app.set_client_focused(true);
    assert_eq!(
        remote_redraw_deadline(&app, Some(at), Some(at), true, false, at),
        None
    );
}
