#![deny(unsafe_code)]
mod anchor;
mod cache;
pub mod jarvis;
mod message;
mod prepared;
mod swarm_collapse;
mod wrapped_line_map;

pub use anchor::{
    Anchor, ContentPos, anchor_at_row, content_pos_at_row, message_row_ranges, resolve,
    resolve_content_pos,
};
pub use cache::{
    MessageCacheContext, centered_wrap_width, clear_message_cache, get_cached_message_lines,
    left_pad_lines_for_centered_mode, project_cached_message_lines,
};
pub use message::{
    DisplayMessage, TranscriptPreviewLabels, display_messages_from_rendered_messages,
    latest_user_transcript_preview, normalize_transcript_preview_text, transcript_preview_line,
    transcript_preview_lines, truncate_transcript_preview,
};
pub use prepared::{
    CopyTarget, EditToolRange, ImageRegion, ImageRegionRender, MessageBoundary, PreparedChatFrame,
    PreparedMessages, PreparedSection, PreparedSectionKind,
};
pub use swarm_collapse::{
    CollapsibleSwarmContent, SWARM_INLINE_BODY_MAX_CHARS, collapse_long_swarm_content,
    encode_collapsible_swarm_content, parse_collapsible_swarm_content, swarm_preview_line,
    toggle_collapsible_swarm_content,
};
pub use wrapped_line_map::WrappedLineMap;
