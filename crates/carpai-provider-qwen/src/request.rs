//! Qwen DashScope API 请求/响应构建工具
//!
//! DashScope 使用 OpenAI 兼容 API，详见:
//! https://help.aliyun.com/zh/model-studio/developer-reference/use-qwen-by-chat-completions

use carpai_message_types::Message;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Qwen Chat Completion 请求体
#[derive(Debug, Serialize)]
pub struct QwenChatRequestBody {
    pub model: String,
    pub messages: Vec<QwenChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repetition_penalty: Option<f32>,
}

/// Qwen 聊天消息
#[derive(Debug, Serialize)]
pub struct QwenChatMessage {
    pub role: String,
    pub content: String,
}

/// Qwen 流式响应块
#[derive(Debug, Deserialize)]
pub struct QwenStreamChunk {
    pub choices: Vec<QwenChoice>,
    #[serde(default)]
    pub usage: Option<QwenUsageInfo>,
}

#[derive(Debug, Deserialize)]
pub struct QwenChoice {
    pub delta: QwenDelta,
    #[serde(rename = "finish_reason")]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct QwenDelta {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub reasoning_content: String,
}

/// Qwen Token 用量信息
#[derive(Debug, Default, Deserialize)]
pub struct QwenUsageInfo {
    #[serde(default)]
    pub input_tokens: u32,
    #[serde(default)]
    pub output_tokens: u32,
    #[serde(default)]
    pub total_tokens: u32,
}

/// Qwen 非流式响应
#[derive(Debug, Deserialize)]
pub struct QwenResponse {
    pub choices: Vec<QwenResponseChoice>,
    #[serde(default)]
    pub usage: Option<QwenUsageInfo>,
}

#[derive(Debug, Deserialize)]
pub struct QwenResponseChoice {
    pub message: QwenResponseMessage,
    #[serde(rename = "finish_reason")]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct QwenResponseMessage {
    pub role: String,
    pub content: String,
}

/// Qwen 请求构建器
pub struct QwenRequestBuilder {
    model: String,
    messages: Vec<QwenChatMessage>,
    stream: bool,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    top_p: Option<f32>,
    top_k: Option<u32>,
    repetition_penalty: Option<f32>,
}

impl QwenRequestBuilder {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            messages: Vec::new(),
            stream: false,
            max_tokens: Some(16384),
            temperature: Some(0.7),
            top_p: None,
            top_k: None,
            repetition_penalty: None,
        }
    }

    pub fn with_system(mut self, system: &str) -> Self {
        if !system.is_empty() {
            self.messages.push(QwenChatMessage {
                role: "system".to_string(),
                content: system.to_string(),
            });
        }
        self
    }

    pub fn with_messages(mut self, messages: &[Message]) -> Self {
        for msg in messages {
            self.messages.push(QwenChatMessage {
                role: msg.role().to_string(),
                content: msg.content_text().unwrap_or_default().to_string(),
            });
        }
        self
    }

    pub fn with_stream(mut self, stream: bool) -> Self {
        self.stream = stream;
        self
    }

    pub fn with_max_tokens(mut self, tokens: u32) -> Self {
        self.max_tokens = Some(tokens);
        self
    }

    pub fn with_temperature(mut self, temp: f32) -> Self {
        self.temperature = Some(temp);
        self
    }

    pub fn build(self) -> Value {
        serde_json::to_value(QwenChatRequestBody {
            model: self.model,
            messages: self.messages,
            stream: Some(self.stream),
            max_tokens: self.max_tokens,
            temperature: self.temperature,
            top_p: self.top_p,
            top_k: self.top_k,
            repetition_penalty: self.repetition_penalty,
        })
        .unwrap_or_default()
    }
}

/// 构建 Qwen Chat Completions URL
pub fn build_qwen_chat_url(api_base: &str) -> String {
    let base = api_base.trim_end_matches('/');
    format!("{}/chat/completions", base)
}

/// 解析 Qwen SSE 流式响应行
/// 返回 (content_text, reasoning_text, finish_reason, usage_info)
pub fn parse_qwen_stream_line(line: &str) -> Option<(String, String, Option<String>, Option<QwenUsageInfo>)> {
    let data = line.strip_prefix("data: ")?.trim();

    if data == "[DONE]" {
        return None;
    }

    let chunk: QwenStreamChunk = serde_json::from_str(data).ok()?;
    let choice = chunk.choices.into_iter().next()?;

    Some((choice.delta.content, choice.delta.reasoning_content, choice.finish_reason, chunk.usage))
}
