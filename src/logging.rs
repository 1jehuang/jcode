//! Server module: logging - stub
pub fn placeholder() -> &'static str { "logging" }


// Stub logging functions
pub fn info(_msg: &str) {}
pub fn warn(_msg: &str) {}
pub fn error(_msg: &str) {}
pub fn debug(_msg: &str) {}
pub fn set_session(_s: &str) {}
pub fn set_provider_info(_p: &str) {}
pub fn current_session() -> String { "default".into() }
