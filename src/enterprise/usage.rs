//! 企业用量统计 — Token 消耗、请求量、模型使用追踪
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/usage.rs

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 用量记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRecord {
    pub org_id: String,
    pub user_id: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub request_count: u64,
    pub timestamp: DateTime<Utc>,
}

/// 用量统计管理器
pub struct UsageManager {
    records: Arc<RwLock<Vec<UsageRecord>>>,
    /// 组织每日聚合缓存
    daily_cache: Arc<RwLock<HashMap<String, OrgDailyUsage>>>,
}

impl UsageManager {
    pub fn new() -> Self {
        Self {
            records: Arc::new(RwLock::new(Vec::new())),
            daily_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 记录一次用量
    pub async fn record_usage(&self, record: UsageRecord) {
        // 更新每日聚合
        let key = format!("{}:{}", record.org_id, record.timestamp.format("%Y-%m-%d"));
        let mut daily = self.daily_cache.write().await;
        daily.entry(key)
            .and_modify(|d| {
                d.total_prompt_tokens += record.prompt_tokens;
                d.total_completion_tokens += record.completion_tokens;
                d.request_count += record.request_count;
            })
            .or_insert_with(|| OrgDailyUsage {
                org_id: record.org_id.clone(),
                date: record.timestamp.format("%Y-%m-%d").to_string(),
                total_prompt_tokens: record.prompt_tokens,
                total_completion_tokens: record.completion_tokens,
                request_count: record.request_count,
            });

        self.records.write().await.push(record);
    }

    /// 获取组织每日用量
    pub async fn get_org_daily_usage(&self, org_id: &str, date: &str) -> Option<OrgDailyUsage> {
        let key = format!("{}:{}", org_id, date);
        self.daily_cache.read().await.get(&key).cloned()
    }

    /// 获取所有组织用量汇总
    pub async fn get_all_org_summary(&self) -> Vec<OrgDailyUsage> {
        self.daily_cache.read().await.values().cloned().collect()
    }

    /// 按模型统计用量
    pub async fn usage_by_model(&self, org_id: &str) -> HashMap<String, ModelUsage> {
        let mut by_model: HashMap<String, ModelUsage> = HashMap::new();
        let records = self.records.read().await;
        for r in records.iter().filter(|r| r.org_id == org_id) {
            by_model.entry(r.model.clone())
                .and_modify(|m| {
                    m.prompt_tokens += r.prompt_tokens;
                    m.completion_tokens += r.completion_tokens;
                    m.requests += r.request_count;
                })
                .or_insert_with(|| ModelUsage {
                    model: r.model.clone(),
                    prompt_tokens: r.prompt_tokens,
                    completion_tokens: r.completion_tokens,
                    requests: r.request_count,
                });
        }
        by_model
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrgDailyUsage {
    pub org_id: String,
    pub date: String,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub request_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUsage {
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub requests: u64,
}
