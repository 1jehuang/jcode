//! 分布式推理调度 — 多节点推理请求分发与负载均衡
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/distributed.rs

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 分布式推理调度器
pub struct DistributedInferenceScheduler {
    tasks: Arc<RwLock<HashMap<String, InferenceTask>>>,
    max_concurrent: usize,
}

impl DistributedInferenceScheduler {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            tasks: Arc::new(RwLock::new(HashMap::new())),
            max_concurrent,
        }
    }

    /// 调度推理任务到节点
    pub async fn schedule(&self, model: &str, prompt: &str, node_id: &str) -> Result<TaskTicket> {
        let current = self.tasks.read().await.len();
        if current >= self.max_concurrent {
            anyhow::bail!("Max concurrent tasks reached ({})", self.max_concurrent);
        }

        let ticket = TaskTicket {
            id: uuid::Uuid::new_v4().to_string(),
            model: model.to_string(),
            node_id: node_id.to_string(),
            status: TaskStatus::Scheduled,
        };

        self.tasks.write().await.insert(ticket.id.clone(), InferenceTask {
            id: ticket.id.clone(),
            model: model.to_string(),
            prompt: prompt.to_string(),
            node_id: node_id.to_string(),
            status: TaskStatus::Scheduled,
            created_at: chrono::Utc::now(),
        });

        tracing::info!("Task {} scheduled: model={} node={}", ticket.id, model, node_id);
        Ok(ticket)
    }

    /// 取消任务
    pub async fn cancel(&self, task_id: &str) -> Result<()> {
        if self.tasks.write().await.remove(task_id).is_some() {
            tracing::info!("Task {} cancelled", task_id);
            Ok(())
        } else {
            anyhow::bail!("Task {} not found", task_id)
        }
    }

    /// 查询运行中的任务
    pub async fn active_tasks(&self) -> Vec<String> {
        self.tasks.read().await.keys().cloned().collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskTicket {
    pub id: String,
    pub model: String,
    pub node_id: String,
    pub status: TaskStatus,
}

#[derive(Debug, Clone)]
struct InferenceTask {
    id: String,
    model: String,
    prompt: String,
    node_id: String,
    status: TaskStatus,
    created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Scheduled,
    Running,
    Completed,
    Failed,
}
