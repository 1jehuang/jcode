//! 虚拟内存推理引擎 — 大模型分页加载与 KV Cache 管理
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/virtual_memory.rs

use anyhow::Result;
use std::sync::Arc;
use tokio::sync::RwLock;

/// VM 推理引擎 — 支持超出物理显存的模型推理
pub struct VMInferenceEngine {
    max_memory_pages: usize,
    loaded_models: Arc<RwLock<Vec<ModelHandle>>>,
}

impl VMInferenceEngine {
    pub fn new(max_memory_pages: usize) -> Self {
        Self {
            max_memory_pages,
            loaded_models: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// 加载模型到虚拟内存（分页）
    pub async fn load_model(&self, model_id: &str, estimated_size: u64) -> Result<ModelHandle> {
        let pages_needed = (estimated_size / (1024 * 1024)) as usize; // per MB
        let mut models = self.loaded_models.write().await;
        let total_pages: usize = models.iter().map(|m| m.page_count).sum();

        if total_pages + pages_needed > self.max_memory_pages {
            anyhow::bail!("Insufficient virtual memory: need {} pages, have {}",
                pages_needed, self.max_memory_pages - total_pages);
        }

        let handle = ModelHandle {
            id: model_id.to_string(),
            page_count: pages_needed,
            loaded: true,
        };
        models.push(handle.clone());
        tracing::info!("Model {} loaded: {} pages", model_id, pages_needed);
        Ok(handle)
    }

    /// 卸载模型释放内存
    pub async fn unload_model(&self, model_id: &str) -> Result<()> {
        let mut models = self.loaded_models.write().await;
        models.retain(|m| m.id != model_id);
        tracing::info!("Model {} unloaded", model_id);
        Ok(())
    }

    /// 已加载模型列表
    pub async fn list_models(&self) -> Vec<String> {
        self.loaded_models.read().await.iter().map(|m| m.id.clone()).collect()
    }
}

#[derive(Debug, Clone)]
pub struct ModelHandle {
    pub id: String,
    pub page_count: usize,
    pub loaded: bool,
}
