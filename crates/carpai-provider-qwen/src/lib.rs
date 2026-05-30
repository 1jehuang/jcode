//! Qwen 通义千问 Provider 工具模块
//!
//! 提供 Qwen DashScope API (OpenAI 兼容) 的请求/响应构建工具。
//!
//! ## 环境变量
//!
//! - `QWEN_API_KEY` 或 `DASHSCOPE_API_KEY` — API Key
//! - `QWEN_API_BASE` — 自定义 API 地址
//! - `QWEN_MODEL` — 默认模型名

pub mod request;

pub use request::{
    QwenRequestBuilder, QwenResponse, QwenStreamChunk, QwenUsageInfo,
    build_qwen_chat_url, parse_qwen_stream_line,
};
