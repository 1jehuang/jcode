//! Key binding types (bridge stub - full impl in crates/carpai-cli)
use std::collections::HashMap;

pub struct CenteredToggleKeys {
    pub toggle: char,
    pub modifiers: Vec<String>,
}

pub struct ModelSwitchKeys {
    pub next: String,     // e.g. "Ctrl+Tab"
    pub previous: String, // e.g. "Ctrl+Shift+Tab"
}

pub struct OptionalBinding {
    pub binding: Option<String>,
}

pub struct ScrollKeys {
    pub up: String,
    pub down: String,
    pub page_up: String,
    pub page_down: String,
    pub home: String,
    pub end: String,
}

pub struct WorkspaceNavigationKeys {
    pub left: String,   // e.g. "Alt+h"
    pub down: String,   // e.g. "Alt+j"
    pub up: String,     // e.g. "Alt+k"
    pub right: String,  // e.g. "Alt+l"
}

pub struct EffortSwitchKeys {
    pub increase: String,
    pub decrease: String,
}

pub fn load_keybinds() -> HashMap<String, String> {
    HashMap::new()
}
