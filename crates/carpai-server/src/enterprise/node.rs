//! 企业节点管理 — 分布式推理节点注册与发现
//!
//! moved from src/enterprise/node.rs by refactor_handlers::move_symbol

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

    pub fn register_node(&mut self, id: String, endpoint: String, gpu_count: u32) {
        let nid = id.clone();
        self.nodes.insert(id, NodeInfo {
            id: nid.clone(),
            endpoint,
            status: NodeStatus::Healthy,
            gpu_count,
            capabilities: vec![],
        });
        tracing::info!("Node registered: {}", nid);
    }

    pub fn healthy_nodes(&self) -> Vec<&NodeInfo> {
        self.nodes
            .values()
            .filter(|n| matches!(n.status, NodeStatus::Healthy))
            .collect()
    }

    pub fn node_count(&self) -> usize { self.nodes.len() }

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
