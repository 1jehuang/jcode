//! Metered billing engine — token-based usage → cost calculation

use crate::types::{BillingPeriod, MeteredUsage, UsageCostBreakdown, ModelCost};
use chrono::Utc;
use uuid::Uuid;

/// Pricing per 1K tokens for each model (in USD)
const MODEL_PRICING: &[(&str, f64, f64)] = &[
    ("carpai-base", 0.0003, 0.0006),   // $0.0003/1K prompt, $0.0006/1K completion
    ("carpai-pro", 0.001, 0.002),
    ("claude-sonnet", 0.003, 0.015),
    ("claude-opus", 0.015, 0.075),
    ("gpt-4", 0.03, 0.06),
];

/// Metering engine for usage-based cost calculation
pub struct MeteringEngine {
    records: Vec<MeteredUsage>,
}

impl MeteringEngine {
    pub fn new() -> Self {
        Self {
            records: Vec::new(),
        }
    }

    /// Record token usage for billing
    pub fn record(
        &mut self,
        org_id: Uuid,
        user_id: Option<Uuid>,
        model_name: &str,
        prompt_tokens: u64,
        completion_tokens: u64,
    ) -> MeteredUsage {
        let cost = calculate_cost(model_name, prompt_tokens, completion_tokens);

        let usage = MeteredUsage {
            id: Uuid::new_v4(),
            org_id,
            user_id,
            model_name: model_name.to_string(),
            prompt_tokens,
            completion_tokens,
            cost_usd: cost,
            recorded_at: Utc::now(),
        };

        self.records.push(usage.clone());
        usage
    }

    /// Get cost breakdown by model
    pub fn breakdown_by_model(&self) -> Vec<ModelCost> {
        let mut by_model: std::collections::HashMap<String, ModelCost> =
            std::collections::HashMap::new();

        for record in &self.records {
            let entry = by_model.entry(record.model_name.clone()).or_insert_with(|| {
                ModelCost {
                    model_name: record.model_name.clone(),
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    cost_usd: 0.0,
                }
            });
            entry.prompt_tokens += record.prompt_tokens;
            entry.completion_tokens += record.completion_tokens;
            entry.cost_usd += record.cost_usd;
        }

        let mut result: Vec<ModelCost> = by_model.into_values().collect();
        result.sort_by(|a, b| b.cost_usd.partial_cmp(&a.cost_usd).unwrap_or(std::cmp::Ordering::Equal));
        result
    }

    /// Get total cost for a period
    pub fn total_cost(&self) -> f64 {
        self.records.iter().map(|r| r.cost_usd).sum()
    }

    /// Generate a cost breakdown report
    pub fn generate_report(&self, period: BillingPeriod) -> UsageCostBreakdown {
        UsageCostBreakdown {
            total_cost_usd: self.total_cost(),
            by_model: self.breakdown_by_model(),
            period,
        }
    }

    /// Clear all records (after invoicing)
    pub fn clear(&mut self) {
        self.records.clear();
    }
}

impl Default for MeteringEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Calculate cost for token usage based on model pricing
pub fn calculate_cost(model_name: &str, prompt_tokens: u64, completion_tokens: u64) -> f64 {
    let (_name, prompt_price, completion_price) = MODEL_PRICING
        .iter()
        .find(|(name, _, _)| *name == model_name)
        .copied()
        .unwrap_or(("default", 0.001, 0.002)); // Default pricing

    let prompt_cost = (prompt_tokens as f64 / 1000.0) * prompt_price;
    let completion_cost = (completion_tokens as f64 / 1000.0) * completion_price;

    (prompt_cost + completion_cost * 100.0).round() / 100.0 // Round to cents
}
