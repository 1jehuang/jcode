pub const JCODE_API_KEY_ENV: &str = "JCODE_API_KEY";
pub const JCODE_API_BASE_ENV: &str = "JCODE_API_BASE";
pub const JCODE_ENV_FILE: &str = ".jcenv";
pub fn default_model() -> crate::provider::models::ModelRoute { crate::provider::models::ModelRoute::default() }
pub fn apply_runtime_env() {}
pub fn clear_runtime_env() {}
pub fn is_runtime_mode_enabled() -> bool { false }
pub fn is_curated_model(_m: &str) -> bool { true }
pub fn canonical_model_id(_m: &str) -> String { _m.to_string() }
pub fn curated_models() -> Vec<crate::provider::models::ModelRoute> { vec![] }
