//! Markdown rendering bridge (stub - full impl in carpai-tui-markdown crate)
pub struct IncrementalMarkdownRenderer;
impl IncrementalMarkdownRenderer {
    pub fn new() -> Self { Self }
    pub fn render(&self, _text: &str) -> String { String::new() }
    pub fn is_render_complete(&self) -> bool { true }
}
// Re-export from carpai-tui-markdown where available
pub use carpai_tui_markdown::*;
