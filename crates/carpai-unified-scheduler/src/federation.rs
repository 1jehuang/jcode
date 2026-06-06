//! 联邦调度器 — Multi-Control-Plane Federation
//!
//! 架构:
//!   Federation Root
//!   ├── Control Plane A (Region US-East)
//!   │   └── HierarchicalScheduler
//!   ├── Control Plane B (Region EU-West)
//!   │   └── HierarchicalScheduler
//!   └── Control Plane C (Region AP-East)
//!       └── HierarchicalScheduler
//!
//! 协议:
//!   - Gossip-based membership (SWIM protocol)
//!   - CRDT state sync (Vector Clock)
//!   - Workload migration (分片+一致性哈希)

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 联邦成员状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemberState { Alive, Suspect, Dead, Left }

/// 联邦成员
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationMember {
    pub id: String,
    pub addr: String,
    pub region: String,
    pub state: MemberState,
    pub generation: u64,
    pub last_seen: u64,
    pub node_count: u32,
    pub gpu_count: u32,
    pub load_avg: f32,
}

/// Vector Clock (CRDT 因果序)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VectorClock(HashMap<String, u64>);

impl VectorClock {
    pub fn increment(&mut self, node: &str) {
        *self.0.entry(node.to_string()).or_default() += 1;
    }
    pub fn merge(&mut self, other: &VectorClock) {
        for (k, v) in &other.0 {
            let e = self.0.entry(k.clone()).or_default();
            *e = (*e).max(*v);
        }
    }
    /// 检查 self 是否 happened-before other
    pub fn happens_before(&self, other: &VectorClock) -> bool {
        self.0.iter().all(|(k, v)| other.0.get(k).copied().unwrap_or(0) >= *v)
    }
}

/// 联邦调度器
pub struct FederationScheduler {
    config: FederationConfig,
    members: Vec<FederationMember>,
    vclock: VectorClock,
    local_workload: HashMap<String, u32>, // task_type → count
    migration_queue: Vec<MigrationTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationConfig {
    pub enabled: bool,
    pub member_id: String,
    pub listen_addr: String,
    pub gossip_interval_ms: u64,
    pub suspicion_timeout_ms: u64,
    pub dead_timeout_ms: u64,
    pub max_members: usize,
    pub auto_migrate: bool,
    pub load_balance_threshold: f32, // 0.0-1.0
}

impl Default for FederationConfig {
    fn default() -> Self {
        Self {
            enabled: false, member_id: String::new(), listen_addr: "0.0.0.0:9100".into(),
            gossip_interval_ms: 1000, suspicion_timeout_ms: 3000, dead_timeout_ms: 15000,
            max_members: 50, auto_migrate: true, load_balance_threshold: 0.3,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MigrationTask {
    pub task_id: String,
    pub source_member: String,
    pub target_member: String,
    pub task_type: String,
    pub priority: u8,
    pub created_at: Instant,
}

impl FederationScheduler {
    pub fn new(config: FederationConfig) -> Self {
        Self {
            config,
            members: Vec::new(),
            vclock: VectorClock::default(),
            local_workload: HashMap::new(),
            migration_queue: Vec::new(),
        }
    }

    /// SWIM gossip round: 探测随机成员
    pub fn gossip_round(&mut self) -> Vec<FederationMember> {
        self.vclock.increment(&self.config.member_id);
        self.members.iter_mut().for_each(|m| {
            let elapsed = Duration::from_secs(self.vclock.0.values().sum::<u64>().saturating_sub(m.last_seen));
            if elapsed.as_millis() as u64 > self.config.dead_timeout_ms
                && m.state != MemberState::Dead {
                m.state = MemberState::Dead;
            } else if elapsed.as_millis() as u64 > self.config.suspicion_timeout_ms
                && m.state == MemberState::Alive {
                m.state = MemberState::Suspect;
            }
        });
        let members_len = self.members.len();
        let max_members = self.config.max_members;
        self.members.retain(|m| m.state != MemberState::Dead || members_len <= max_members);
        self.members.clone()
    }

    /// 一致性哈希: 确定任务归属哪个控制面
    pub fn consistent_hash(&self, task_id: &str, num_planes: usize) -> usize {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        task_id.hash(&mut h);
        (h.finish() as usize) % num_planes.max(1)
    }

    /// 注册成员
    pub fn register(&mut self, member: FederationMember) {
        if let Some(existing) = self.members.iter_mut().find(|m| m.id == member.id) {
            *existing = member;
        } else {
            self.members.push(member);
        }
    }

    /// 获取活跃成员
    pub fn alive_members(&self) -> Vec<&FederationMember> {
        self.members.iter().filter(|m| m.state == MemberState::Alive || m.state == MemberState::Suspect).collect()
    }

    /// 自动负载均衡检查
    pub fn check_auto_migrate(&mut self) -> bool {
        if !self.config.auto_migrate { return false; }
        let alive = self.alive_members();
        if alive.len() < 2 { return false; }

        let loads: Vec<f32> = alive.iter().map(|m| m.load_avg).collect();
        let avg = loads.iter().sum::<f32>() / loads.len() as f32;
        let max = loads.iter().cloned().fold(0.0_f32, f32::max);
        (max - avg) / avg.max(0.001) > self.config.load_balance_threshold
    }
}
