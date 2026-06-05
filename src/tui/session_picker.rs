//! Session picker stub
pub struct SessionPicker;
impl SessionPicker { pub fn new() -> Self { Self } }
#[derive(Debug, Clone)]
pub enum ResumeTarget { Latest, Specific(String) }
