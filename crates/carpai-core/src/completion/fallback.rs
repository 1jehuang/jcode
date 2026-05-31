//! Auto Local→Cloud Fallback Router
//!
//! Automatically switches inference target when local compute is insufficient:
//!
//! ```text
//! ProviderRequest → HealthCheck(local)
//!   → Alive → CpuEngine::chat()       (local inference)
//!   → Dead  → DeepseekProvider::chat() (cloud inference)
//!   → Cooldown → Auto-recover local after cooldown period
//! ```
//!
//! ## Reused Components
//!
//! - `crates/carpai-cpu-inference` CpuEngine (local)
//! - `crates/carpai-llm` DeepseekProvider (cloud)
//! - Health check via HTTP ping on llama.cpp ports

use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Inference target
#[derive(Debug, Clone, PartialEq)]
pub enum InferenceTarget {
    Local { model: String },
    Cloud { provider: String, model: String },
}

/// Fallback router status
#[derive(Debug, Clone)]
pub struct FallbackStatus {
    pub target: InferenceTarget,
    pub switched_at: Instant,
    pub fail_count: u32,
    pub cooldown_until: Option<Instant>,
}

/// Strategy for automatic model selection
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FallbackStrategy {
    /// Simple: fail count → switch (default)
    Simple,
    /// Cost-aware: prefer cheaper model, switch when cost exceeds threshold
    CostAware { max_cost_per_request_usd: f64 },
    /// Latency-aware: prefer faster model, switch when latency > threshold
    LatencyAware { max_latency_ms: u64 },
    /// Hybrid: combine cost + latency with weighted scoring
    Hybrid {
        cost_weight: f64,
        latency_weight: f64,
        max_cost_per_request_usd: f64,
        max_latency_ms: u64,
    },
}

impl Default for FallbackStrategy {
    fn default() -> Self { Self::Simple }
}

/// Cost and latency tracking for a model
#[derive(Debug, Clone)]
pub struct ModelPerformance {
    pub model: String,
    pub provider: String,
    pub avg_cost_per_request_usd: f64,
    pub avg_latency_ms: u64,
    pub total_requests: u64,
    pub success_rate: f64,
}

impl Default for ModelPerformance {
    fn default() -> Self {
        Self {
            model: String::new(),
            provider: String::new(),
            avg_cost_per_request_usd: 0.0,
            avg_latency_ms: 0,
            total_requests: 0,
            success_rate: 1.0,
        }
    }
}

/// Automatic fallback router — manages Local ↔ Cloud switching
#[allow(dead_code)]
pub struct AutoFallbackRouter {
    local_models: Vec<String>,
    cloud_model: String,
    status: Arc<RwLock<FallbackStatus>>,
    health_check_interval: Duration,
    max_failures_before_fallback: u32,
    cooldown_secs: u64,
    /// Cost/latency tracking per model
    model_perf: Arc<RwLock<Vec<ModelPerformance>>>,
    /// Selection strategy
    strategy: FallbackStrategy,
    /// Optional MoA weight learner for intelligent model selection
    moa_learner: Option<Arc<crate::completion::moa_learner::MoaWeightLearner>>,
}

impl AutoFallbackRouter {
    pub fn new(local_models: Vec<String>, cloud_model: &str) -> Self {
        Self::with_strategy(local_models, cloud_model, FallbackStrategy::default())
    }

    /// Create with custom fallback strategy
    pub fn with_strategy(local_models: Vec<String>, cloud_model: &str, strategy: FallbackStrategy) -> Self {
        let target = if !local_models.is_empty() {
            InferenceTarget::Local {
                model: local_models[0].clone(),
            }
        } else {
            InferenceTarget::Cloud {
                provider: "deepseek".to_string(),
                model: cloud_model.to_string(),
            }
        };

        Self {
            local_models,
            cloud_model: cloud_model.to_string(),
            status: Arc::new(RwLock::new(FallbackStatus {
                target,
                switched_at: Instant::now(),
                fail_count: 0,
                cooldown_until: None,
            })),
            health_check_interval: Duration::from_secs(30),
            max_failures_before_fallback: 3,
            cooldown_secs: 120,
            model_perf: Arc::new(RwLock::new(Vec::new())),
            strategy,
            moa_learner: None,
        }
    }

    /// Integrate MoA weight learner for intelligent model selection.
    /// The MoA learner uses task categorization and historical performance
    /// to pick the best model (GLM5.1/Qwen3.6/Kimi2.6/DeepSeek-V4-flash).
    pub fn with_moa_learner(mut self, learner: Arc<crate::completion::moa_learner::MoaWeightLearner>) -> Self {
        self.moa_learner = Some(learner);
        self
    }

    /// Resolve current inference target (auto-detects local/cloud)
    ///
    /// Call before each inference; automatically checks local health and switches.
    pub async fn resolve_target(&self) -> InferenceTarget {
        let status = self.status.read().await;

        if let Some(cooldown) = status.cooldown_until {
            if Instant::now() < cooldown {
                return InferenceTarget::Cloud {
                    provider: "deepseek".to_string(),
                    model: self.cloud_model.clone(),
                };
            }
        }

        match &status.target {
            InferenceTarget::Local { model } => {
                if status.fail_count >= self.max_failures_before_fallback {
                    drop(status);
                    self.switch_to_cloud().await;
                    InferenceTarget::Cloud {
                        provider: "deepseek".to_string(),
                        model: self.cloud_model.clone(),
                    }
                } else {
                    InferenceTarget::Local {
                        model: model.clone(),
                    }
                }
            }
            InferenceTarget::Cloud { .. } => {
                if self.check_local_health_quick().await {
                    drop(status);
                    self.switch_back_to_local().await;
                    let s = self.status.read().await;
                    match &s.target {
                        InferenceTarget::Local { model } => InferenceTarget::Local {
                            model: model.clone(),
                        },
                        _ => InferenceTarget::Cloud {
                            provider: "deepseek".to_string(),
                            model: self.cloud_model.clone(),
                        },
                    }
                } else {
                    InferenceTarget::Cloud {
                        provider: "deepseek".to_string(),
                        model: self.cloud_model.clone(),
                    }
                }
            }
        }
    }

    /// Report inference failure (triggers fallback counter)
    pub async fn report_failure(&self, error: &str) {
        let mut status = self.status.write().await;
        status.fail_count += 1;

        if status.fail_count >= self.max_failures_before_fallback {
            status.target = InferenceTarget::Cloud {
                provider: "deepseek".to_string(),
                model: self.cloud_model.clone(),
            };
            status.switched_at = Instant::now();
            tracing::warn!(
                "[AutoFallback] Local model failed {} times, switching to cloud. Last error: {}",
                status.fail_count,
                error
            );
        }
    }

    /// Report inference success (resets failure counter)
    pub async fn report_success(&self) {
        let mut status = self.status.write().await;
        status.fail_count = 0;
    }

    /// Switch to cloud
    async fn switch_to_cloud(&self) {
        let mut status = self.status.write().await;
        status.target = InferenceTarget::Cloud {
            provider: "deepseek".to_string(),
            model: self.cloud_model.clone(),
        };
        status.switched_at = Instant::now();
        status.cooldown_until = Some(Instant::now() + Duration::from_secs(self.cooldown_secs));
        tracing::info!(
            "[AutoFallback] Switched to cloud (Deepseek {})",
            self.cloud_model
        );
    }

    /// Switch back to local
    async fn switch_back_to_local(&self) {
        if let Some(model) = self.local_models.first() {
            let mut status = self.status.write().await;
            status.target = InferenceTarget::Local {
                model: model.clone(),
            };
            status.fail_count = 0;
            status.cooldown_until = None;
            status.switched_at = Instant::now();
            tracing::info!("[AutoFallback] Switched back to local model: {}", model);
        }
    }

    /// Quick health check — HTTP ping local llama.cpp process ports
    async fn check_local_health_quick(&self) -> bool {
        for port in 18000..18100u16 {
            let url = format!("http://127.0.0.1:{}/health", port);
            match reqwest::get(&url).await {
                Ok(resp) if resp.status().is_success() => return true,
                _ => continue,
            }
        }
        false
    }

    /// Get current fallback status (for logging/display)
    pub async fn status_summary(&self) -> String {
        let s = self.status.read().await;
        let target_str = match &s.target {
            InferenceTarget::Local { model } => format!("local/{}", model),
            InferenceTarget::Cloud { provider, model } => {
                format!("cloud/{}/{}", provider, model)
            }
        };
        let cooldown = s
            .cooldown_until
            .map(|c| {
                let remaining = c.saturating_duration_since(Instant::now()).as_secs();
                format!("{}s", remaining)
            })
            .unwrap_or_else(|| "none".to_string());

        format!(
            "Target: {} | Failures: {}/{} | Cooldown: {} | Uptime: {:?}",
            target_str,
            s.fail_count,
            self.max_failures_before_fallback,
            cooldown,
            Instant::now().saturating_duration_since(s.switched_at)
        )
    }

    // ====================================================================
    // Enhanced: Cost-aware & latency-aware model selection
    // ====================================================================

    /// Register model performance data for strategy-based selection
    pub async fn register_model_performance(&self, perf: ModelPerformance) {
        let mut perfs = self.model_perf.write().await;
        if let Some(existing) = perfs.iter_mut().find(|p| p.model == perf.model) {
            *existing = perf;
        } else {
            perfs.push(perf);
        }
    }

    /// Select best model based on configured strategy
    pub async fn select_best_model(&self) -> InferenceTarget {
        let perfs = self.model_perf.read().await;
        match self.strategy {
            FallbackStrategy::Simple => self.resolve_target().await,
            FallbackStrategy::CostAware { max_cost_per_request_usd } => {
                if let Some(best) = perfs.iter()
                    .filter(|p| p.avg_cost_per_request_usd <= max_cost_per_request_usd && p.success_rate > 0.5)
                    .min_by(|a, b| a.avg_cost_per_request_usd.partial_cmp(&b.avg_cost_per_request_usd).unwrap())
                {
                    InferenceTarget::Local { model: best.model.clone() }
                } else {
                    self.switch_to_cloud().await;
                    InferenceTarget::Cloud {
                        provider: "deepseek".to_string(),
                        model: self.cloud_model.clone(),
                    }
                }
            }
            FallbackStrategy::LatencyAware { max_latency_ms } => {
                if let Some(best) = perfs.iter()
                    .filter(|p| p.avg_latency_ms <= max_latency_ms && p.success_rate > 0.5)
                    .min_by(|a, b| a.avg_latency_ms.cmp(&b.avg_latency_ms))
                {
                    InferenceTarget::Local { model: best.model.clone() }
                } else {
                    self.switch_to_cloud().await;
                    InferenceTarget::Cloud {
                        provider: "deepseek".to_string(),
                        model: self.cloud_model.clone(),
                    }
                }
            }
            FallbackStrategy::Hybrid { cost_weight, latency_weight, max_cost_per_request_usd, max_latency_ms } => {
                let mut scored: Vec<(f64, &ModelPerformance)> = perfs.iter()
                    .filter(|p| {
                        p.avg_cost_per_request_usd <= max_cost_per_request_usd
                        && p.avg_latency_ms <= max_latency_ms
                        && p.success_rate > 0.5
                    })
                    .map(|p| {
                        let cost_score = 1.0 / (p.avg_cost_per_request_usd + 0.001);
                        let latency_score = 1.0 / (p.avg_latency_ms as f64 + 1.0);
                        let weighted = cost_score * cost_weight + latency_score * latency_weight;
                        (weighted, p)
                    })
                    .collect();
                scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                if let Some(best) = scored.first() {
                    InferenceTarget::Local { model: best.1.model.clone() }
                } else {
                    self.switch_to_cloud().await;
                    InferenceTarget::Cloud {
                        provider: "deepseek".to_string(),
                        model: self.cloud_model.clone(),
                    }
                }
            }
        }
    }

    /// 🔗 MoA Integration: select best model using learned weights.
    /// Uses MoaWeightLearner's task categorization and historical performance
    /// to pick the optimal model for each request.
    pub async fn select_with_moa(&self, prompt: &str) -> InferenceTarget {
        if let Some(ref learner) = self.moa_learner {
            let model = learner.select_model(prompt).await;
            InferenceTarget::Local { model }
        } else {
            self.select_best_model().await
        }
    }

    /// Smart recovery: after cooldown, try local with degraded expectations
    pub async fn smart_recovery(&self) -> bool {
        if !self.check_local_health_quick().await {
            return false;
        }
        // Local is healthy: try to recover
        let mut status = self.status.write().await;
        if let Some(cooldown) = status.cooldown_until {
            if Instant::now() < cooldown {
                return false; // still in cooldown
            }
        }
        status.fail_count = 0;
        status.cooldown_until = None;
        status.switched_at = Instant::now();
        true
    }
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_initial_target_is_local() {
        let router = AutoFallbackRouter::new(vec!["qwen3-72b-int4".to_string()], "deepseek-chat");
        let target = router.resolve_target().await;
        assert!(matches!(target, InferenceTarget::Local { .. }));
    }

    #[tokio::test]
    async fn test_fallback_to_cloud_after_failures() {
        let router = AutoFallbackRouter::new(vec!["qwen3-72b-int4".to_string()], "deepseek-chat");
        router.report_failure("timeout").await;
        router.report_failure("OOM").await;
        router.report_failure("crash").await;

        let target = router.resolve_target().await;
        assert!(matches!(target, InferenceTarget::Cloud { .. }));
    }

    #[test]
    fn test_no_local_models_starts_in_cloud() {
        let router = AutoFallbackRouter::new(vec![], "deepseek-chat");
        let status = router.status.blocking_read();
        assert!(matches!(status.target, InferenceTarget::Cloud { .. }));
    }

    #[tokio::test]
    async fn test_report_success_resets_counter() {
        let router = AutoFallbackRouter::new(vec!["qwen3-72b-int4".to_string()], "deepseek-chat");

        router.report_failure("err1").await;
        router.report_failure("err2").await;
        router.report_success().await;

        let status = router.status.read().await;
        assert_eq!(status.fail_count, 0);
    }

    #[tokio::test]
    async fn test_status_summary_format() {
        let router = AutoFallbackRouter::new(vec!["qwen3-72b-int4".to_string()], "deepseek-chat");
        let summary = router.status_summary().await;
        assert!(summary.contains("Target:"));
        assert!(summary.contains("Failures:"));
        assert!(summary.contains("qwen3-72b-int4"));
    }

    #[tokio::test]
    async fn test_resolve_target_returns_cloneable_data() {
        let router = AutoFallbackRouter::new(
            vec!["model-a".to_string(), "model-b".to_string()],
            "cloud-model",
        );

        let target = router.resolve_target().await;
        match target {
            InferenceTarget::Local { model } => {
                assert_eq!(model, "model-a");
            }
            _ => panic!("Expected local target"),
        }
    }
}
