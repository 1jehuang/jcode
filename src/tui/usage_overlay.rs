//! Usage overlay stub
pub struct UsageOverlay;
impl UsageOverlay { pub fn new() -> Self { Self } }
#[derive(Debug, Clone)]
pub enum UsageOverlayStatus { Idle, Loading, Ready }
