//! Action types for TUI rendering (stub - full impl in crates/carpai-cli)

pub struct ActionRegistry {
    global_actions: Vec<ActionDefinition>,
}

pub struct ActionDefinition {
    pub action_type: ActionType,
    pub icon: char,
    pub label: String,
    pub default_shortcut: Option<KeyBinding>,
    pub applicable_block_types: Vec<BlockTypeFilter>,
    pub description: String,
}

pub struct KeyBinding {
    pub key: char,
    pub modifiers: Vec<KeyModifier>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ActionType {
    Copy, Edit, Delete, Pin, Retry, Cancel,
    Expand, Collapse, OpenFile, RunCommand,
    Inspect, Toggle, Navigate, Execute,
}

#[derive(Debug, Clone)]
pub enum KeyModifier { Ctrl, Alt, Shift }

#[derive(Debug, Clone)]
pub enum BlockTypeFilter {
    All,
    Only(Vec<super::ui_blocks::BlockType>),
    Exclude(Vec<super::ui_blocks::BlockType>),
}
