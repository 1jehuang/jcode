//! Action system integration (stub - full impl in crates/carpai-cli)

use std::collections::HashMap;
use super::ui_actions::{ActionRegistry, ActionType};

pub struct ActionSystem {
    action_registry: ActionRegistry,
    action_handlers: HashMap<ActionType, Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>>,
}
