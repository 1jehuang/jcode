//! Command block types for TUI rendering (stub - full impl in crates/carpai-cli)
//! Types exported via pub use in mod.rs

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use chrono::{DateTime, Utc};

pub struct CommandBlock {
    pub id: Uuid,
    pub block_type: BlockType,
    pub header: BlockHeader,
    pub content: BlockContent,
    pub status: BlockStatus,
    pub actions: Vec<BlockAction>,
    pub timestamp: DateTime<Utc>,
    pub duration_ms: Option<u64>,
    pub is_collapsed: bool,
}

#[derive(Debug, Clone)]
pub enum BlockType {
    Reasoning,
    ToolCall,
    ToolResult,
    UserInput,
    SystemNotification,
    Error,
    MultiLineOutput,
}

#[derive(Debug, Clone)]
pub struct BlockHeader;

#[derive(Debug, Clone)]
pub enum BlockContent {
    PlainText,
    FormattedText,
    JsonTree,
    Table,
    Diff,
    Code,
    Progress,
    Collapsible,
}

#[derive(Debug, Clone)]
pub enum BlockStatus {
    Running { progress: f32 },
    Success,
    Warning,
    Failed { error_msg: String },
    Skipped,
    Pending,
}

#[derive(Debug, Clone)]
pub struct BlockAction;
