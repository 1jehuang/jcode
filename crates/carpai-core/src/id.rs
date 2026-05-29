//! ID generation utilities — migrated from root src/id.rs

use uuid::Uuid;

/// Generate a new unique ID
pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

/// Extract a human-readable session name from an ID
pub fn extract_session_name(id: &str) -> Option<String> {
    let clean = id.split('-').collect::<Vec<_>>();
    clean.first().map(|s| s.to_string())
}

/// Generate a memorable session ID
pub fn new_memorable_session_id() -> String {
    let adjectives = ["bright", "cool", "fast", "keen", "calm", "bold", "warm", "safe"];
    let nouns = ["fox", "owl", "bee", "elk", "hawk", "wolf", "deer", "hare"];
    let mut rng = rand::thread_rng();
    use rand::Rng;
    format!(
        "{}-{}-{}",
        adjectives[rng.gen_range(0..adjectives.len())],
        nouns[rng.gen_range(0..nouns.len())],
        &Uuid::new_v4().to_string()[..8]
    )
}

/// Generate a memorable server ID
pub fn new_memorable_server_id() -> (String, String) {
    let id = format!("srv-{}", &Uuid::new_v4().to_string()[..8]);
    let secret = Uuid::new_v4().to_string();
    (id, secret)
}

/// Server icon
pub fn server_icon() -> &'static str {
    "🖥️"
}

/// Session icon
pub fn session_icon() -> &'static str {
    "💬"
}
