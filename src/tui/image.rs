//! Image module stub
pub struct ImageDisplayParams { pub width: u32, pub height: u32, pub format: String }
impl ImageDisplayParams { pub fn from_terminal() -> Self { Self { width: 80, height: 24, format: "ascii".into() } } }
#[derive(Debug, Clone)]
pub enum ImageProtocol { Kitty, ITerm2, Sixel }
impl ImageProtocol { pub fn detect() -> Self { ImageProtocol::ITerm2 } pub fn is_supported(&self) -> bool { true } }
pub fn display_image(_params: &ImageDisplayParams, _protocol: ImageProtocol) -> Result<(), String> { Ok(()) }
