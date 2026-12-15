pub(super) use jcode_tui_style::theme::{
    accent_color, ai_color, ai_text, asap_color, blend_color, border_color, dim_color,
    file_link_color, header_icon_color, header_name_color, header_session_color, pending_color,
    prompt_entry_bg_color, prompt_entry_color, prompt_entry_shimmer_color, queued_color,
    rainbow_prompt_color, system_message_color, tool_color, user_bg, user_color, user_text,
    warning_color,
};

use ratatui::prelude::*;

/// Centre Rail telemetry ink: the hush colour that carries durable-but-not-current
/// text (elapsed clocks, token counters, transport labels, tool intent). It is
/// deliberately not the general dim role — dim is the softest hint ink, while
/// hush must stay legible next to the live green phase text.
pub(super) fn hush_color() -> Color {
    dim_color()
}

pub(super) fn activity_indicator_frame_index(elapsed: f32, fps: f32) -> usize {
    jcode_tui_style::theme::activity_indicator_frame_index(
        elapsed,
        fps,
        crate::perf::tui_policy().enable_decorative_animations,
    )
}

pub(super) fn activity_indicator(elapsed: f32, fps: f32) -> &'static str {
    jcode_tui_style::theme::activity_indicator(
        elapsed,
        fps,
        crate::perf::tui_policy().enable_decorative_animations,
    )
}
