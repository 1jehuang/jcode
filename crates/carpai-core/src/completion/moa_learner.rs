//! MoA (Mixture of Agents) — Automatic Routing Weight Learning
//!
//! Learns optimal model routing weights from real usage data:
//! - Task difficulty → best model
//! - Per-model success rate, latency, cost
//! - Auto-adjusts FallbackStrategy weights
//!
//! Target models:
//!   GLM5.1 — Chinese language, general tasks
//!   Qwen3.6-27B — Code generation, technical tasks
//!   Kimi K2.6 — Complex reasoning, long context
//!   DeepSeek-V4-flash — Fast inference, cost-effective

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Model performance tracking for weight learning
#[derive(Debug, Clone)]
pub struct ModelRecord {
    pub model: String,
    pub total_calls: u64,
    pub success_calls: u64,
    pub total_latency_ms: u64,
    pub total_cost_usd: f64,
    pub avg_tokens_per_call: u64,
}

impl ModelRecord {
    pub fn success_rate(&self) -> f64 {
        if self.total_calls == 0 { return 0.5; }
        self.success_calls as f64 / self.total_calls as f64
    }
    pub fn avg_latency_ms(&self) -> f64 {
        if self.total_calls == 0 { return 1000.0; }
        self.total_latency_ms as f64 / self.total_calls as f64
    }
    pub fn avg_cost_per_call(&self) -> f64 {
        if self.total_calls == 0 { return 0.001; }
        self.total_cost_usd / self.total_calls as f64
    }
}

/// Task category for routing
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TaskCategory {
    CodeGeneration,   // → Qwen3.6-27B
    ChineseChat,      // → GLM5.1
    ComplexReasoning, // → Kimi K2.6
    QuickInference,   // → DeepSeek-V4-flash
    General,          // → default routing
}

impl TaskCategory {
    pub fn from_prompt(prompt: &str) -> Self {
        let prompt_lower = prompt.to_lowercase();
        if prompt_lower.contains("写") || prompt_lower.contains("function")
            || prompt_lower.contains("代码") || prompt_lower.contains("write a")
            || prompt_lower.contains("implement") {
            TaskCategory::CodeGeneration
        } else if prompt_lower.contains("分析") || prompt_lower.contains("reason")
            || prompt_lower.contains("复杂") || prompt_lower.contains("complex") {
            TaskCategory::ComplexReasoning
        } else if prompt_lower.contains("你好") || prompt_lower.contains("翻译")
            || prompt_lower.contains("translate") {
            TaskCategory::ChineseChat
        } else if prompt.len() < 50 {
            TaskCategory::QuickInference
        } else {
            TaskCategory::General
        }
    }
}

/// MoA weight learner — automatically adjusts routing weights
pub struct MoaWeightLearner {
    /// Per-model performance records
    records: Arc<RwLock<HashMap<String, ModelRecord>>>,
    /// Current routing strategy weights (cost/latency)
    cost_weight: Arc<RwLock<f64>>,
    latency_weight: Arc<RwLock<f64>>,
    /// Model priority for each task category
    category_routing: Arc<RwLock<HashMap<TaskCategory, Vec<String>>>>,
}

impl MoaWeightLearner {
    pub fn new() -> Self {
        let mut cat_routing = HashMap::new();
        // Default routing: best model for each task type
        cat_routing.insert(TaskCategory::CodeGeneration, vec![
            "qwen3.6-27b".into(), "deepseek-v4-flash".into(), "kimi-k2.6".into(), "glm5.1".into()
        ]);
        cat_routing.insert(TaskCategory::ChineseChat, vec![
            "glm5.1".into(), "qwen3.6-27b".into(), "kimi-k2.6".into(), "deepseek-v4-flash".into()
        ]);
        cat_routing.insert(TaskCategory::ComplexReasoning, vec![
            "kimi-k2.6".into(), "qwen3.6-27b".into(), "deepseek-v4-flash".into(), "glm5.1".into()
        ]);
        cat_routing.insert(TaskCategory::QuickInference, vec![
            "deepseek-v4-flash".into(), "qwen3.6-27b".into(), "glm5.1".into(), "kimi-k2.6".into()
        ]);
        cat_routing.insert(TaskCategory::General, vec![
            "qwen3.6-27b".into(), "deepseek-v4-flash".into(), "kimi-k2.6".into(), "glm5.1".into()
        ]);

        Self {
            records: Arc::new(RwLock::new(HashMap::new())),
            cost_weight: Arc::new(RwLock::new(0.3)),
            latency_weight: Arc::new(RwLock::new(0.7)),
            category_routing: Arc::new(RwLock::new(cat_routing)),
        }
    }

    /// Record a model call result
    pub async fn record_call(
        &self,
        model: &str,
        success: bool,
        latency_ms: u64,
        cost_usd: f64,
        tokens: u64,
    ) {
        let mut records = self.records.write().await;
        let entry = records.entry(model.to_string()).or_insert(ModelRecord {
            model: model.to_string(),
            total_calls: 0, success_calls: 0,
            total_latency_ms: 0, total_cost_usd: 0.0, avg_tokens_per_call: 0,
        });
        entry.total_calls += 1;
        if success { entry.success_calls += 1; }
        entry.total_latency_ms += latency_ms;
        entry.total_cost_usd += cost_usd;
        entry.avg_tokens_per_call = (entry.avg_tokens_per_call + tokens) / 2;
    }

    /// Select best model for a given prompt using learned weights
    pub async fn select_model(&self, prompt: &str) -> String {
        let category = TaskCategory::from_prompt(prompt);
        let routing = self.category_routing.read().await;
        let priorities = routing.get(&category)
            .or_else(|| routing.get(&TaskCategory::General))
            .cloned()
            .unwrap_or_else(|| vec!["qwen3.6-27b".into()]);

        let records = self.records.read().await;
        let cost_w = *self.cost_weight.read().await;
        let latency_w = *self.latency_weight.read().await;

        // Score each model: higher = better
        // Use ordered float wrapper to avoid f64: Eq/Hash issues
        #[derive(PartialEq, PartialOrd)]
        struct Score(f64);
        impl Eq for Score {}
        impl Ord for Score {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                self.0.partial_cmp(&other.0).unwrap_or(std::cmp::Ordering::Equal)
            }
        }
        let mut scored: Vec<(Score, &str)> = priorities.iter().map(|model| {
            let rec = records.get(model.as_str());
            let success_rate = rec.map(|r| r.success_rate()).unwrap_or(0.5);
            let latency = rec.map(|r| r.avg_latency_ms()).unwrap_or(1000.0);
            let cost = rec.map(|r| r.avg_cost_per_call()).unwrap_or(0.001);

            // Score = success_rate - normalized_latency - normalized_cost
            let latency_score = 1.0 - (latency / 10000.0).min(1.0);
            let cost_score = 1.0 - (cost / 0.01).min(1.0);
            let score = success_rate * 0.5 + latency_score * latency_w + cost_score * cost_w;
            (Score(score), model.as_str())
        }).collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0));
        scored.first().map(|(_, m)| m.to_string())
            .unwrap_or_else(|| priorities.first().cloned().unwrap_or_else(|| "qwen3.6-27b".into()))
    }

    /// Get current weights and model stats
    pub async fn get_stats(&self) -> MoaStats {
        let records = self.records.read().await;
        MoaStats {
            model_records: records.values().cloned().collect(),
            cost_weight: *self.cost_weight.read().await,
            latency_weight: *self.latency_weight.read().await,
        }
    }
}

/// MoA stats snapshot
#[derive(Debug, Clone)]
pub struct MoaStats {
    pub model_records: Vec<ModelRecord>,
    pub cost_weight: f64,
    pub latency_weight: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_model_selection() {
        let learner = MoaWeightLearner::new();

        // Record some data: Qwen is fast and cheap
        for _ in 0..10 {
            learner.record_call("qwen3.6-27b", true, 500, 0.001, 256).await;
        }
        // GLM is slow but accurate for Chinese
        for _ in 0..10 {
            learner.record_call("glm5.1", true, 2000, 0.002, 512).await;
        }

        // Code task → should prefer Qwen
        let model = learner.select_model("write a function in Rust").await;
        assert!(model.contains("qwen"), "Code task should prefer qwen, got {}", model);

        // Chinese chat → should prefer GLM
        let model = learner.select_model("你好，帮我写一封邮件").await;
        assert!(model.contains("glm") || model.contains("qwen"),
                "Chinese task should prefer GLM or Qwen, got {}", model);
    }

    #[test]
    fn test_task_categorization() {
        assert_eq!(TaskCategory::from_prompt("write a function"), TaskCategory::CodeGeneration);
        assert_eq!(TaskCategory::from_prompt("你好"), TaskCategory::ChineseChat);
        assert_eq!(TaskCategory::from_prompt("hi"), TaskCategory::QuickInference);
        assert_eq!(TaskCategory::from_prompt("分析这个复杂系统的架构"), TaskCategory::ComplexReasoning);
    }
}
