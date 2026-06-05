//! UI streaming stub
pub struct StreamBuffer { buffer: String }
impl StreamBuffer { pub fn new() -> Self { Self { buffer: String::new() } }
    pub fn append(&mut self, s: &str) { self.buffer.push_str(s); }
    pub fn take(&mut self) -> String { std::mem::take(&mut self.buffer) }
}
