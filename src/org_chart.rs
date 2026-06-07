//! AI 公司编排 — 对标 paperclipai/paperclip (40K⭐) 零人类公司控制面
//!
//! Org Chart + 预算控制 + 心跳调度 + 目标分级
//!
//! 架构:
//!   CEO → CTO/PM → TechLead → SeniorEng → JuniorEng + QA
//!   每层有预算上限、心跳间隔、审批权限

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};

static ORG: OnceLock<OrgChart> = OnceLock::new();

pub fn global() -> &'static OrgChart {
    ORG.get_or_init(OrgChart::default)
}

pub fn init() { global(); }

// ═══════════════════════════════════════════════════════════════
//  Org Chart
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct OrgRole {
    pub title: String,           // "CEO" | "CTO" | "PM" | "Senior Engineer"
    pub level: u32,              // 0=CEO, 1=C-level, 2=Lead, 3=Senior, 4=Junior
    pub budget_limit_usd: f64,   // 每日预算上限
    pub can_approve_deploy: bool,
    pub heartbeat_secs: u64,     // 心跳间隔
    pub tasks: Vec<String>,      // 分配的任务
}

#[derive(Debug)]
pub struct OrgChart {
    pub roles: RwLock<HashMap<String, OrgRole>>,
    pub budget_spent: RwLock<f64>,
    pub budget_limit: RwLock<f64>,
    pub last_heartbeat: RwLock<HashMap<String, Instant>>,
}

impl Default for OrgChart {
    fn default() -> Self {
        let mut roles = HashMap::new();
        roles.insert("ceo".into(), OrgRole {
            title: "CEO".into(), level: 0, budget_limit_usd: 100.0,
            can_approve_deploy: true, heartbeat_secs: 600, tasks: vec![],
        });
        roles.insert("cto".into(), OrgRole {
            title: "CTO".into(), level: 1, budget_limit_usd: 80.0,
            can_approve_deploy: true, heartbeat_secs: 300, tasks: vec![],
        });
        roles.insert("pm".into(), OrgRole {
            title: "PM".into(), level: 2, budget_limit_usd: 30.0,
            can_approve_deploy: false, heartbeat_secs: 300, tasks: vec![],
        });
        roles.insert("senior-eng".into(), OrgRole {
            title: "Senior Engineer".into(), level: 3, budget_limit_usd: 25.0,
            can_approve_deploy: false, heartbeat_secs: 120, tasks: vec![],
        });
        roles.insert("junior-eng".into(), OrgRole {
            title: "Junior Engineer".into(), level: 4, budget_limit_usd: 10.0,
            can_approve_deploy: false, heartbeat_secs: 60, tasks: vec![],
        });
        roles.insert("qa".into(), OrgRole {
            title: "QA".into(), level: 4, budget_limit_usd: 15.0,
            can_approve_deploy: false, heartbeat_secs: 60, tasks: vec![],
        });

        Self {
            roles: RwLock::new(roles),
            budget_spent: RwLock::new(0.0),
            budget_limit: RwLock::new(200.0), // 默认公司预算 $200/day
            last_heartbeat: RwLock::new(HashMap::new()),
        }
    }
}

impl OrgChart {
    // ── Org Chart 管理 ──

    pub fn list_roles(&self) -> Vec<OrgRole> {
        self.roles.read().unwrap().values().cloned().collect()
    }

    pub fn assign_task(&self, role_id: &str, task: &str) {
        if let Some(role) = self.roles.write().unwrap().get_mut(role_id) {
            role.tasks.push(task.to_string());
        }
    }

    // ── 预算控制 (对标 paperclip budget) ──

    pub fn set_budget_limit(&self, limit_usd: f64) {
        *self.budget_limit.write().unwrap() = limit_usd;
        info!("💵 Company budget set: ${}/day", limit_usd);
    }

    pub fn spend(&self, amount_usd: f64, role_id: &str) -> Result<(), String> {
        let limit = *self.budget_limit.read().unwrap();
        let mut spent = self.budget_spent.write().unwrap();

        if *spent + amount_usd > limit {
            return Err(format!("💸 Budget exceeded: ${:.2}/{:.2}", *spent + amount_usd, limit));
        }

        // 角色级预算检查
        if let Some(role) = self.roles.read().unwrap().get(role_id) {
            let role_spent = spent.clone(); // simplified: no per-role tracking yet
            if role_spent + amount_usd > role.budget_limit_usd {
                return Err(format!("💸 Role '{}' budget exceeded: ${:.2}/{}", role_id, role_spent + amount_usd, role.budget_limit_usd));
            }
        }

        *spent += amount_usd;
        Ok(())
    }

    pub fn budget_status(&self) -> (f64, f64, f64) {
        let limit = *self.budget_limit.read().unwrap();
        let spent = *self.budget_spent.read().unwrap();
        (spent, limit, limit - spent)
    }

    // ── 心跳调度 (对标 paperclip heartbeat) ──

    pub fn heartbeat(&self, role_id: &str) {
        self.last_heartbeat.write().unwrap()
            .insert(role_id.to_string(), Instant::now());
    }

    pub fn check_heartbeat(&self, role_id: &str) -> HeartbeatStatus {
        let hb = self.last_heartbeat.read().unwrap();
        let role = self.roles.read().unwrap();

        match (hb.get(role_id), role.get(role_id)) {
            (Some(last), Some(role_def)) => {
                let elapsed = last.elapsed().as_secs();
                if elapsed > role_def.heartbeat_secs * 2 {
                    HeartbeatStatus::Stale { last_seen_secs: elapsed }
                } else if elapsed > role_def.heartbeat_secs {
                    HeartbeatStatus::Slow { last_seen_secs: elapsed }
                } else {
                    HeartbeatStatus::Alive
                }
            }
            _ => HeartbeatStatus::Unknown,
        }
    }

    pub fn stale_roles(&self) -> Vec<String> {
        self.roles.read().unwrap().keys()
            .filter(|id| matches!(self.check_heartbeat(id), HeartbeatStatus::Stale { .. }))
            .cloned()
            .collect()
    }

    // ── 目标分级 (paperclip OKR) ──

    pub fn okr_summary(&self) -> String {
        let roles = self.roles.read().unwrap();
        let mut summary = String::from("🏢 Org Chart OKR Summary:\n");
        for (id, role) in roles.iter().sorted_by_key(|(_, r)| r.level) {
            summary.push_str(&format!("  [L{}] {} (${:.0}/day, {} tasks)\n",
                role.level, role.title, role.budget_limit_usd, role.tasks.len()));
        }
        summary
    }
}

#[derive(Debug)]
pub enum HeartbeatStatus {
    Alive,
    Slow { last_seen_secs: u64 },
    Stale { last_seen_secs: u64 },
    Unknown,
}

// Helper: sorted iter for HashMap
trait SortedByKey {
    fn sorted_by_key<K: Ord, F: FnMut(&(&String, &OrgRole)) -> K>(&self, f: F) -> Vec<(&String, &OrgRole)>;
}

impl SortedByKey for HashMap<String, OrgRole> {
    fn sorted_by_key<K: Ord, F: FnMut(&(&String, &OrgRole)) -> K>(&self, f: F) -> Vec<(&String, &OrgRole)> {
        let mut v: Vec<_> = self.iter().collect();
        v.sort_by_key(|pair| f(pair));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_budget_control() {
        let org = OrgChart::default();
        assert!(org.spend(10.0, "junior-eng").is_ok());
        assert!(org.spend(50.0, "junior-eng").is_err()); // > $10 role limit
    }

    #[test]
    fn test_heartbeat() {
        let org = OrgChart::default();
        org.heartbeat("ceo");
        assert!(matches!(org.check_heartbeat("ceo"), HeartbeatStatus::Alive));
        assert!(matches!(org.check_heartbeat("nonexistent"), HeartbeatStatus::Unknown));
    }

    #[test]
    fn test_list_roles() {
        let org = OrgChart::default();
        assert_eq!(org.list_roles().len(), 6);
    }
}
