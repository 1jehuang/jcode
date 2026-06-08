//! CarpAI AI Panel — carpai-desk 独有组件
//!
//! 四个子面板:
//!   1. chat_view — AI 对话 (Ctrl+J)
//!   2. inline_hint — 内联补全 (Ctrl+K)
//!   3. perf_panel — 12 指标性能仪表盘
//!   4. deploy_view — Moso 远程部署

pub mod chat_view;
pub mod inline_hint;
pub mod perf_panel;
pub mod deploy_view;

/// 面板配置
pub struct AiPanelConfig {
    pub server_addr: String,
    pub auto_connect: bool,
}
