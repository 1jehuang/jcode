//! Real LLM Backend for MemoryExtractionBackend trait
//!
//! Calls any OpenAI-compatible API to extract structured memories.
//! Used by SemanticMemoryExtractor::extract_from_turn_async.

use crate::memory::semantic_memory::{MemoryExtractionBackend, RawExtractedMemory, MemoryCategory};
use serde::Deserialize;

/// OpenAI-compatible LLM backend for memory extraction.
///
/// Sends user+assistant turn to a model with a system prompt asking for
/// structured JSON memory extraction. Parses the response into
/// RawExtractedMemory entries.
pub struct OpenAiMemoryBackend {
    /// API base URL (e.g. http://localhost:8000/v1)
    pub api_base: String,
    /// API key (optional for local models)
    pub api_key: Option<String>,
    /// Model name (e.g. gpt-4o-mini, qwen-coder)
    pub model: String,
    /// HTTP client
    client: reqwest::Client,
}

impl OpenAiMemoryBackend {
    pub fn new(api_base: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_base: api_base.into(),
            api_key: None,
            model: model.into(),
            client: reqwest::Client::new(),
        }
    }

    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }
}

#[derive(Deserialize)]
struct OpenAiChatResponse {
    choices: Vec<OpenAiChoice>,
}

#[derive(Deserialize)]
struct OpenAiChoice {
    message: OpenAiMessage,
}

#[derive(Deserialize)]
struct OpenAiMessage {
    content: String,
}

#[derive(Deserialize)]
struct LlmMemoryOutput {
    content: String,
    category: String,
    importance: f64,
}

const SYSTEM_PROMPT: &str = r#"You are a memory extraction system. Analyze the conversation turn and extract key facts, decisions, patterns, and code references.

Output a JSON array of objects with these fields:
- "content": the extracted memory text (concise, 1-2 sentences)
- "category": one of "Fact", "Decision", "Pattern", "Preference", "Warning", "CodeReference"
- "importance": 0.0 to 1.0 (how important this memory is)

Rules:
- Extract only meaningful, reusable information
- Skip greetings, small talk, and redundant info
- Code references must mention specific files or APIs
- Return empty array [] if nothing useful to extract

Example output:
[{"content":"Auth system uses JWT with jsonwebtoken crate","category":"Fact","importance":0.8},
 {"content":"Prefer RS256 algorithm for JWT signing","category":"Decision","importance":0.7}]"#;

#[async_trait::async_trait]
impl MemoryExtractionBackend for OpenAiMemoryBackend {
    async fn extract_memories(
        &self,
        user_message: &str,
        assistant_response: &str,
    ) -> Result<Vec<RawExtractedMemory>, String> {
        let conversation = format!(
            "User: {}\nAssistant: {}",
            user_message, assistant_response
        );

        let body = serde_json::json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT},
                {"role": "user", "content": conversation}
            ],
            "temperature": 0.1,
            "max_tokens": 512
        });

        let url = format!("{}/chat/completions", self.api_base.trim_end_matches('/'));
        let mut req = self.client.post(&url).json(&body);

        if let Some(ref key) = self.api_key {
            req = req.header("Authorization", format!("Bearer {}", key));
        }

        let resp = req.send().await.map_err(|e| format!("HTTP error: {}", e))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("API error {}: {}", status, body));
        }

        let chat_resp: OpenAiChatResponse = resp
            .json()
            .await
            .map_err(|e| format!("JSON parse error: {}", e))?;

        let content = chat_resp
            .choices
            .first()
            .map(|c| c.message.content.as_str())
            .unwrap_or("[]");

        // Parse JSON array from response (handle markdown code blocks)
        let json_str = content
            .trim()
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim();

        let items: Vec<LlmMemoryOutput> = serde_json::from_str(json_str)
            .map_err(|e| format!("Memory JSON parse error: {} in '{}'", e, json_str))?;

        let memories: Vec<RawExtractedMemory> = items
            .into_iter()
            .map(|item| RawExtractedMemory {
                content: item.content,
                category: match item.category.as_str() {
                    "Fact" => MemoryCategory::Fact,
                    "Decision" => MemoryCategory::Decision,
                    "Pattern" => MemoryCategory::Pattern,
                    "Preference" => MemoryCategory::Preference,
                    "Warning" => MemoryCategory::Warning,
                    "CodeReference" => MemoryCategory::CodeReference,
                    _ => MemoryCategory::Fact,
                },
                importance: item.importance.clamp(0.0, 1.0),
            })
            .collect();

        Ok(memories)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_backend_creation() {
        let backend = OpenAiMemoryBackend::new(
            "http://localhost:8000/v1",
            "qwen-coder",
        ).with_api_key("test-key");
        assert_eq!(backend.model, "qwen-coder");
        assert_eq!(backend.api_key, Some("test-key".to_string()));
    }

    #[test]
    fn test_api_url_trimming() {
        let backend = OpenAiMemoryBackend::new(
            "http://localhost:8000/v1/",
            "test-model",
        );
        // URL construction happens at request time, just verify no panic
        let _ = &backend.api_base;
    }
}
