//! Hard token and USD cost budget guards for sessions and parallel swarms.
//!
//! Prevents runaway multi-agent loops by evaluating cumulative usage at turn
//! boundaries and returning a structured `BudgetStatus` (`Ok`, `Warning`, or
//! `Exceeded`) so callers can stop cleanly and emit a concise summary.

use serde::{Deserialize, Serialize};

/// Configurable token and/or USD spending ceiling.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BudgetCap {
    /// Hard ceiling on cumulative total tokens (input + output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Hard ceiling on cumulative estimated USD cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    /// Fraction in `(0.0, 1.0)` at which `BudgetStatus::Warning` fires (default: `0.8`).
    #[serde(default = "default_warn_at_fraction")]
    pub warn_at_fraction: f64,
}

fn default_warn_at_fraction() -> f64 {
    0.8
}

impl Default for BudgetCap {
    fn default() -> Self {
        Self {
            max_tokens: None,
            max_cost_usd: None,
            warn_at_fraction: default_warn_at_fraction(),
        }
    }
}

impl BudgetCap {
    pub fn is_unbounded(&self) -> bool {
        self.max_tokens.is_none() && self.max_cost_usd.is_none()
    }
}

/// Outcome returned after evaluating cumulative usage against a [`BudgetCap`].
#[derive(Debug, Clone, PartialEq)]
pub enum BudgetStatus {
    /// Usage is safely below the warning threshold (or no cap is configured).
    Ok,
    /// Usage crossed `warn_at_fraction` of the configured ceiling.
    Warning { percent_used: u8, summary: String },
    /// Usage reached or exceeded the hard ceiling; caller should stop cleanly.
    Exceeded {
        reason: String,
        used_tokens: u64,
        used_cost_usd: f64,
    },
}

/// Accumulates token and cost usage across turns or swarm workers.
#[derive(Debug, Clone, Default)]
pub struct BudgetTracker {
    cap: BudgetCap,
    used_input_tokens: u64,
    used_output_tokens: u64,
    used_cost_usd: f64,
}

impl BudgetTracker {
    pub fn new(cap: BudgetCap) -> Self {
        Self {
            cap,
            ..Default::default()
        }
    }

    pub fn cap(&self) -> &BudgetCap {
        &self.cap
    }

    pub fn used_tokens(&self) -> u64 {
        self.used_input_tokens
            .saturating_add(self.used_output_tokens)
    }

    pub fn used_cost_usd(&self) -> f64 {
        self.used_cost_usd
    }

    /// Record one completed turn or subagent usage report and evaluate the cap.
    pub fn record(&mut self, input_tokens: u64, output_tokens: u64, cost_usd: f64) -> BudgetStatus {
        self.used_input_tokens = self.used_input_tokens.saturating_add(input_tokens);
        self.used_output_tokens = self.used_output_tokens.saturating_add(output_tokens);
        if cost_usd.is_finite() && cost_usd > 0.0 {
            self.used_cost_usd += cost_usd;
        }
        self.status()
    }

    /// Evaluate the current cumulative usage against the configured cap.
    pub fn status(&self) -> BudgetStatus {
        let total_tokens = self.used_tokens();

        if let Some(max_tokens) = self.cap.max_tokens {
            if max_tokens > 0 && total_tokens >= max_tokens {
                return BudgetStatus::Exceeded {
                    reason: format!("token budget reached ({total_tokens}/{max_tokens} tokens)"),
                    used_tokens: total_tokens,
                    used_cost_usd: self.used_cost_usd,
                };
            }
        }

        if let Some(max_cost) = self.cap.max_cost_usd {
            if max_cost.is_finite() && max_cost > 0.0 && self.used_cost_usd >= max_cost {
                return BudgetStatus::Exceeded {
                    reason: format!(
                        "cost budget reached (${:.4}/${:.4})",
                        self.used_cost_usd, max_cost
                    ),
                    used_tokens: total_tokens,
                    used_cost_usd: self.used_cost_usd,
                };
            }
        }

        let warn_frac = self.cap.warn_at_fraction.clamp(0.1, 0.99);
        let mut worst_ratio: f64 = 0.0;
        if let Some(max_tokens) = self.cap.max_tokens.filter(|&m| m > 0) {
            worst_ratio = worst_ratio.max(total_tokens as f64 / max_tokens as f64);
        }
        if let Some(max_cost) = self.cap.max_cost_usd.filter(|&c| c.is_finite() && c > 0.0) {
            worst_ratio = worst_ratio.max(self.used_cost_usd / max_cost);
        }

        if worst_ratio >= warn_frac {
            let pct = (worst_ratio * 100.0).round().clamp(1.0, 99.0) as u8;
            return BudgetStatus::Warning {
                percent_used: pct,
                summary: self.summary_line(),
            };
        }

        BudgetStatus::Ok
    }

    /// Compact one-line status suitable for TUI footers and stop reports.
    pub fn summary_line(&self) -> String {
        let tok_part = match self.cap.max_tokens {
            Some(max) => format!("{}/{} tok", self.used_tokens(), max),
            None => format!("{} tok", self.used_tokens()),
        };
        let cost_part = match self.cap.max_cost_usd {
            Some(max) => format!("${:.4}/${:.2}", self.used_cost_usd, max),
            None => format!("${:.4}", self.used_cost_usd),
        };
        format!("{tok_part} · {cost_part}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbounded_tracker_always_returns_ok() {
        let mut t = BudgetTracker::new(BudgetCap::default());
        assert!(t.cap().is_unbounded());
        assert_eq!(t.record(500_000, 100_000, 12.5), BudgetStatus::Ok);
    }

    #[test]
    fn token_cap_warns_then_exceeds_cleanly() {
        let mut t = BudgetTracker::new(BudgetCap {
            max_tokens: Some(10_000),
            max_cost_usd: None,
            warn_at_fraction: 0.8,
        });
        assert_eq!(t.record(4_000, 1_000, 0.0), BudgetStatus::Ok);
        assert!(matches!(
            t.record(3_000, 500, 0.0),
            BudgetStatus::Warning {
                percent_used: 85,
                ..
            }
        ));
        assert!(matches!(
            t.record(1_500, 0, 0.0),
            BudgetStatus::Exceeded {
                used_tokens: 10_000,
                ..
            }
        ));
    }

    #[test]
    fn cost_cap_triggers_exceeded_even_when_tokens_under_limit() {
        let mut t = BudgetTracker::new(BudgetCap {
            max_tokens: Some(1_000_000),
            max_cost_usd: Some(1.0),
            warn_at_fraction: 0.8,
        });
        assert_eq!(t.record(1_000, 200, 0.5), BudgetStatus::Ok);
        assert!(matches!(
            t.record(1_000, 200, 0.6),
            BudgetStatus::Exceeded { .. }
        ));
        assert!(t.summary_line().contains("$1.1000/$1.00"));
    }
}
