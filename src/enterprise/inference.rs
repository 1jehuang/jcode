//! 企业级推理引擎 — CPU/GPU 推理统一管理
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/cpu_inference.rs

use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 统一推理引擎 — 管理多个模型后端
pub struct InferenceEngine {
    models: Arc<RwLock<HashMap<String, ModelConfig>>>,
}

impl InferenceEngine {
    pub fn new() -> Self {
        Self {
            models: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 注册可用模型
    pub async fn register_model(&self, id: &str, backend: Backend) {
        self.models.write().await.insert(id.to_string(), ModelConfig {
            id: id.to_string(),
            backend,
        });
    }

    /// 列出可用模型
    pub async fn list_models(&self) -> Vec<String> {
        self.models.read().await.keys().cloned().collect()
    }

    /// 选择最适合的模型后端
    pub async fn select_backend(&self, model: &str) -> Option<Backend> {
        self.models.read().await.get(model).map(|c| c.backend)
    }
}

impl Default for InferenceEngine {
    fn default() -> Self { Self::new() }
}

#[derive(Debug, Clone, Copy)]
pub enum Backend {
    Cpu,
    Gpu,
    VirtualMemory,
}

#[derive(Debug, Clone)]
struct ModelConfig {
    id: String,
    backend: Backend,
}
