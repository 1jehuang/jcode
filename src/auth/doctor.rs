pub fn recommended_actions(_p: &str, _a: &(), _v: Option<&str>) -> Vec<String> { vec![] }
pub fn diagnostics(_p: &str, _a: &(), _v: Option<&str>) {}
pub fn needs_attention(_a: &(), _v: Option<&str>) -> bool { false }
pub fn validation_is_stale(_ts: i64) -> bool { false }
