//! Stdin detection
pub struct StdinState { pub is_piped: bool, pub content: Option<String> }
impl StdinState {
    pub fn detect() -> Self { Self { is_piped: false, content: None } }
    pub const Reading: StdinState = StdinState { is_piped: true, content: None };
}
