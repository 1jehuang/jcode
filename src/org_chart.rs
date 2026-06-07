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
            budget_limit: RwLock::new(200.0),
            last_heartbeat: RwLock::new(HashMap::new()),
            okrs: RwLock::new(Vec::new()),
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

    // ── 目标分级 (paperclip OKR: Objective→Key Result→Task) ──

    /// 设置公司级 Objective
    pub fn set_company_objective(&self, objective: &str, owner: &str) {
        self.okrs.write().unwrap().push(Okr {
            objective: objective.to_string(),
            owner: owner.to_string(),
            key_results: vec![],
            progress_pct: 0.0,
            status: OkrStatus::Active,
        });
        info!("🎯 Company OKR set: {} (owner: {})", objective, owner);
    }

    /// 添加 Key Result 到指定 Objective
    pub fn add_key_result(&self, obj_idx: usize, kr: &str, target: f64, unit: &str) {
        if let Some(okr) = self.okrs.write().unwrap().get_mut(obj_idx) {
            okr.key_results.push(KeyResult {
                description: kr.to_string(),
                target, current: 0.0, unit: unit.to_string(),
                status: KrStatus::NotStarted,
            });
            info!("📊 KR added: {} (target: {:.1}{})", kr, target, unit);
        }
    }

    /// 更新 Key Result 进度
    pub fn update_kr_progress(&self, obj_idx: usize, kr_idx: usize, current: f64) {
        if let Some(okr) = self.okrs.write().unwrap().get_mut(obj_idx) {
            if let Some(kr) = okr.key_results.get_mut(kr_idx) {
                kr.current = current;
                kr.status = if current >= kr.target { KrStatus::Achieved }
                    else if current > 0.0 { KrStatus::InProgress }
                    else { KrStatus::NotStarted };

                // 重新计算 Objective 进度
                let total: f64 = okr.key_results.iter().map(|k| {
                    (k.current / k.target.max(1.0)).min(1.0)
                }).sum();
                okr.progress_pct = if okr.key_results.is_empty() { 0.0 }
                    else { total / okr.key_results.len() as f64 * 100.0 };

                if okr.progress_pct >= 100.0 {
                    okr.status = OkrStatus::Completed;
                }
            }
        }
    }

    /// OKR 完整摘要 (带进度条)
    pub fn okr_summary(&self) -> String {
        let okrs = self.okrs.read().unwrap();
        let roles = self.roles.read().unwrap();
        let mut s = String::from("🏢 Company OKR:\n");

        for (i, okr) in okrs.iter().enumerate() {
            let bar = progress_bar(okr.progress_pct);
            s.push_str(&format!("  🎯 O{}: {} → {} [{:.0}%] {}\n",
                i+1, okr.objective, okr.owner, okr.progress_pct, bar));
            for (j, kr) in okr.key_results.iter().enumerate() {
                let kr_bar = if kr.current >= kr.target { "✅".to_string() }
                    else if kr.current > 0.0 { format!("{:.0}%", kr.current/kr.target*100.0) }
                    else { "⬜".into() };
                s.push_str(&format!("    📊 KR{}.{}: {} → {:.1}/{:.1}{} {}\n",
                    i+1, j+1, kr.description, kr.current, kr.target, kr.unit, kr_bar));
            }
        }

        // 角色对齐
        s.push_str("\n🏗 Role Alignment:\n");
        for (id, role) in roles.iter().sorted_by_key(|(_, r)| r.level) {
            s.push_str(&format!("  [L{}] {} → budget ${:.0}/day | {}/{} tasks done\n",
                role.level, role.title, role.budget_limit_usd,
                role.tasks.iter().filter(|t| t.starts_with("[x]")).count(),
                role.tasks.len()));
        }
        s
    }

    /// OKR 健康检查
    pub fn okr_health(&self) -> OkrHealth {
        let okrs = self.okrs.read().unwrap();
        if okrs.is_empty() { return OkrHealth { status: "No OKRs set".into(), alerts: vec![] }; }

        let mut alerts = Vec::new();
        let total_progress: f64 = okrs.iter().map(|o| o.progress_pct).sum();
        let avg = total_progress / okrs.len() as f64;

        if avg < 20.0 { alerts.push("🚨 Objectives severely behind".into()); }
        else if avg < 50.0 { alerts.push("⚠ Objectives at risk".into()); }
        else if avg >= 90.0 { alerts.push("🔥 On track for completion".into()); }

        for okr in okrs.iter() {
            for kr in &okr.key_results {
                if kr.status == KrStatus::NotStarted {
                    alerts.push(format!("📌 KR '{}' not started", kr.description));
                }
            }
        }

        OkrHealth { status: format!("{:.0}% avg progress", avg), alerts }
    }

    // 内部: Objects & Key Results 存储
    pub okrs: RwLock<Vec<Okr>>,
}

#[derive(Debug, Clone)]
pub struct Okr {
    pub objective: String,
    pub owner: String,
    pub key_results: Vec<KeyResult>,
    pub progress_pct: f64,
    pub status: OkrStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OkrStatus { Active, Completed, Cancelled }

#[derive(Debug, Clone)]
pub struct KeyResult {
    pub description: String,
    pub target: f64,
    pub current: f64,
    pub unit: String,       // "%" | "个" | "次" | "ms" | "req/s"
    pub status: KrStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KrStatus { NotStarted, InProgress, Achieved }

pub struct OkrHealth {
    pub status: String,
    pub alerts: Vec<String>,
}

fn progress_bar(pct: f64) -> String {
    let filled = (pct / 10.0) as usize;
    let empty = 10 - filled;
    format!("[{}{}]", "█".repeat(filled), "░".repeat(empty))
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

    #[test]
    fn test_okr_hierarchy() {
        let org = OrgChart::default();
        org.set_company_objective("Launch v1.0 with 99.9% uptime", "ceo");
        org.add_key_result(0, "Deploy to K8s", 1.0, "次");
        org.add_key_result(0, "Test coverage", 85.0, "%");
        org.add_key_result(0, "P99 latency", 200.0, "ms");

        org.update_kr_progress(0, 0, 1.0); // 部署完成
        org.update_kr_progress(0, 1, 70.0); // 覆盖率 70%
        org.update_kr_progress(0, 2, 180.0); // 延迟 180ms (越低越好)

        let summary = org.okr_summary();
        assert!(summary.contains("Launch v1.0"));
        assert!(summary.contains("Deploy to K8s"));
        assert!(summary.contains("Test coverage"));

        let health = org.okr_health();
        assert!(health.alerts.iter().any(|a| a.contains("not started")));
    }
}
}
