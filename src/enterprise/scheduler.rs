//! 企业级任务调度器 — 推理请求调度与负载均衡
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/distributed.rs

use crate::enterprise::node::{NodeManager, NodeStatus};
use anyhow::Result;
use std::collections::VecDeque;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 任务调度器 — 将推理请求分发到最优节点
pub struct TaskScheduler {
    node_manager: Arc<RwLock<NodeManager>>,
    queue: Arc<RwLock<VecDeque<InferenceTask>>>,
}

impl TaskScheduler {
    pub fn new() -> Self {
        Self {
            node_manager: Arc::new(RwLock::new(NodeManager::new())),
            queue: Arc::new(RwLock::new(VecDeque::new())),
        }
    }

    /// 提交推理任务
    pub async fn submit(&self, task: InferenceTask) -> Result<TaskHandle> {
        let nodes = self.node_manager.read().await;
        let healthy = nodes.healthy_nodes();
        if healthy.is_empty() {
            // 排队等待
            self.queue.write().await.push_back(task.clone());
            return Ok(TaskHandle {
                id: uuid::Uuid::new_v4().to_string(),
                status: TaskStatus::Pending,
            });
        }

        // 选择第一个健康节点
        let selected = &healthy[0];
        let handle = TaskHandle {
            id: uuid::Uuid::new_v4().to_string(),
            status: TaskStatus::Running,
        };
        tracing::info!("Task {} scheduled to node {}", handle.id, selected.id);
        Ok(handle)
    }
}

impl Default for TaskScheduler {
    fn default() -> Self { Self::new() }
}

#[derive(Debug, Clone)]
pub struct InferenceTask {
    pub model: String,
    pub prompt: String,
    pub max_tokens: u32,
    pub temperature: f32,
}

#[derive(Debug)]
pub struct TaskHandle {
    pub id: String,
    pub status: TaskStatus,
}

#[derive(Debug)]
pub enum TaskStatus {
    Pending,
    Running,
    Completed(String),
    Failed(String),
}
