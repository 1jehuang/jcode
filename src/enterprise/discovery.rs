//! 企业节点发现 — mDNS/Broadcast 自动发现推理节点
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/discovery.rs

use crate::enterprise::node::NodeInfo;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 节点发现管理器
pub struct DiscoveryManager {
    nodes: Arc<RwLock<HashMap<String, DiscoveredNode>>>,
    heartbeat_timeout_secs: u64,
}

impl DiscoveryManager {
    pub fn new(heartbeat_timeout_secs: u64) -> Self {
        Self {
            nodes: Arc::new(RwLock::new(HashMap::new())),
            heartbeat_timeout_secs,
        }
    }

    /// 注册节点
    pub async fn register(&self, id: String, endpoint: String, capabilities: Vec<String>) {
        self.nodes.write().await.insert(id.clone(), DiscoveredNode {
            id,
            endpoint,
            capabilities,
            last_heartbeat: chrono::Utc::now(),
            online: true,
        });
    }

    /// 接收心跳
    pub async fn heartbeat(&self, node_id: &str) -> bool {
        if let Some(node) = self.nodes.write().await.get_mut(node_id) {
            node.last_heartbeat = chrono::Utc::now();
            node.online = true;
            return true;
        }
        false
    }

    /// 获取在线节点列表
    pub async fn online_nodes(&self) -> Vec<DiscoveredNode> {
        let now = chrono::Utc::now();
        self.nodes.read().await.values()
            .filter(|n| n.online && (now - n.last_heartbeat).num_seconds() < self.heartbeat_timeout_secs as i64)
            .cloned()
            .collect()
    }

    /// 标记超时节点离线
    pub async fn check_timeouts(&self) -> usize {
        let now = chrono::Utc::now();
        let mut offline_count = 0;
        for node in self.nodes.write().await.values_mut() {
            if node.online && (now - node.last_heartbeat).num_seconds() >= self.heartbeat_timeout_secs as i64 {
                node.online = false;
                offline_count += 1;
                tracing::warn!("Node {} timed out (last heartbeat: {})", node.id, node.last_heartbeat);
            }
        }
        offline_count
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredNode {
    pub id: String,
    pub endpoint: String,
    pub capabilities: Vec<String>,
    pub last_heartbeat: chrono::DateTime<chrono::Utc>,
    pub online: bool,
}
