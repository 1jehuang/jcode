use super::*;

/// Attach the live redraw-schedule decision to a `draw-stats` payload.
///
/// Frame cost alone cannot explain a choppy animation: a screen can render each
/// frame in 4ms and still look laggy because the scheduler only asks for a few
/// frames per second. Reporting the resolved interval and the policy FPS next
/// to the measured draw rate makes that distinction obvious.
pub(super) fn attach_redraw_schedule_debug(payload: &mut serde_json::Value, app: &App) {
    let Some(map) = payload.as_object_mut() else {
        return;
    };
    let policy = crate::perf::tui_policy();
    map.insert(
        "redraw_schedule".to_string(),
        serde_json::json!({
            "interval_ms": crate::tui::redraw_interval(app).as_millis() as u64,
            "tail_catchup_active": crate::tui::ui::tail_catchup_active(),
            "stream_reveal_pending": crate::tui::TuiState::stream_reveal_pending(app),
            "animation_fps": policy.animation_fps,
            "redraw_fps": policy.redraw_fps,
            "tier": format!("{:?}", policy.tier),
            "decorative_animations": policy.enable_decorative_animations,
            "idle_animation_active": crate::tui::idle_donut_active(app),
            "idle_animation_area": crate::tui::ui::last_idle_animation_area()
                .map(|a| serde_json::json!([a.x, a.y, a.width, a.height])),
            "client_focused": crate::tui::TuiState::client_focused(app),
            "window_visibility": crate::tui::window_visibility::current().label(),
            "wake_sources": super::super::wake_stats::snapshot(),
            "periodic_redraw_required": crate::tui::periodic_redraw_required(app),
            // Unlike `idle_animation.last_full_frame_reason`, which is sticky,
            // this is evaluated against current state, so an expired notice
            // cannot masquerade as the thing pinning the loop at animation
            // cadence. Diagnosing the fresh-spawn lag needed exactly this
            // distinction, and the field had been dropped while the function
            // it calls stayed behind as dead code.
            "current_full_frame_reason": crate::tui::current_full_frame_redraw_reason(app),
            // Latency the user actually feels: key read -> frame flushed. Reported
            // here because render/flush timings only cover work inside a draw and
            // say nothing about a keystroke waiting for one to start.
            "key_to_paint": crate::tui::ui::key_to_paint_debug_json(),
            // The notice text/age, so a notice that keeps re-arming (and so keeps
            // the loop at animation cadence) is identifiable rather than anonymous.
            "status_notice": crate::tui::TuiState::status_notice(app),
            "learn_hint": crate::tui::TuiState::learn_hint(app),
            "has_notification": crate::tui::TuiState::has_notification(app),
            "is_processing": crate::tui::TuiState::is_processing(app),
        }),
    );
}
