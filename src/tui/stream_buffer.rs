//! Stream buffer bridge (stub)
pub struct StreamBuffer(String);
impl StreamBuffer {
    pub fn new() -> Self { Self(String::new()) }
    pub fn append(&mut self, s: &str) { self.0.push_str(s); }
    pub fn take(&mut self) -> String { std::mem::take(&mut self.0) }
}
pub use carpai_tui_core::stream_buffer::*;
