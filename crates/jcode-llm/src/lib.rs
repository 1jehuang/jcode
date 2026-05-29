//! LLM Provider Abstractions
//!
//! Shared types for model configuration and provider metadata.
//! This crate serves as a lightweight dependency for crates that need
//! LLM-related type definitions without pulling in heavy inference code.

use serde::{Deserialize, Serialize};

/// Provider configuration for an LLM backend
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmProviderConfig {
    /// Provider type identifier (e.g., "openai", "ollama", "anthropic")
    pub provider_type: String,
    /// API endpoint URL
    pub endpoint: Option<String>,
    /// API key (stored encrypted in production)
    pub api_key: Option<String>,
    /// Default model name
    pub model: String,
    /// Request timeout in seconds
    pub timeout_secs: u64,
    /// Max retries on failure
    pub max_retries: u32,
}

impl Default for LlmProviderConfig {
    fn default() -> Self {
        Self {
            provider_type: "ollama".into(),
            endpoint: Some("http://localhost:11434".into()),
            api_key: None,
            model: "qwen2.5-coder:7b".into(),
            timeout_secs: 120,
            max_retries: 3,
        }
    }
}

/// Model capability flags
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelCapability {
    TextGeneration,
    ChatCompletion,
    CodeCompletion,
    FunctionCalling,
    Vision,
    Embeddings,
}

/// Model information with metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelMeta {
    pub id: String,
    pub name: String,
    pub context_length: usize,
    pub capabilities: Vec<ModelCapability>,
    pub provider: String,
}
