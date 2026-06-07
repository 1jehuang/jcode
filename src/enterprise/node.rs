//! 企业节点管理 — 分布式推理节点注册与发现
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/discovery.rs

use anyhow::Result;
use std::collections::HashMap;

/// 节点管理器 — 管理分布式推理节点生命周期
pub struct NodeManager {
    nodes: HashMap<String, NodeInfo>,
}

impl NodeManager {
    pub fn new() -> Self {
        Self {
            nodes: HashMap::new(),
        }
    }

    /// 注册新节点到集群
    pub fn register_node(&mut self, id: String, endpoint: String, gpu_count: u32) {
        self.nodes.insert(id.clone(), NodeInfo {
            id,
            endpoint,
            status: NodeStatus::Healthy,
            gpu_count,
            capabilities: vec![],
        });
        tracing::info!("Node registered: {}", id);
    }

    /// 获取健康节点列表
    pub fn healthy_nodes(&self) -> Vec<&NodeInfo> {
        self.nodes
            .values()
            .filter(|n| matches!(n.status, NodeStatus::Healthy))
            .collect()
    }

    /// 获取节点数量
    pub fn node_count(&self) -> usize { self.nodes.len() }

    /// 标记节点离线
    pub fn mark_offline(&mut self, node_id: &str) -> Result<()> {
        if let Some(node) = self.nodes.get_mut(node_id) {
            node.status = NodeStatus::Offline;
            tracing::warn!("Node marked offline: {}", node_id);
        }
        Ok(())
    }
}

impl Default for NodeManager {
    fn default() -> Self { Self::new() }
}

#[derive(Debug, Clone)]
pub struct NodeInfo {
    pub id: String,
    pub endpoint: String,
    pub status: NodeStatus,
    pub gpu_count: u32,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeStatus {
    Healthy,
    Busy,
    Offline,
}
