//! Skill Optimizer — Microsoft SkillOpt inspired self-evolving agent skills
//!
//! Treats skill text as trainable parameters. Each epoch:
//! 1. Rollout: run current skill on batch of tasks, collect scores
//! 2. Reflect: analyze failure mini-batch for patterns, success batch for retention
//! 3. Edit: generate bounded text edits (add/delete/replace) within budget
//! 4. Gate: validate candidate on held-out set, accept only if better
//!
//! Without SkillOpt: hand-crafted skills, one-shot generated, or uncontrolled self-revision
//! With SkillOpt: GPT-5.5 averaged +23.5% improvement, all benchmarks at or near best

use std::collections::HashMap;

/// A skill under optimization
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OptimizableSkill {
    pub name: String,
    pub current_text: String,
    pub version: u32,
    pub best_score: f64,
    pub rejected_edits: Vec<String>,  // negative feedback memory
    pub evolution_history: Vec<EvolutionStep>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EvolutionStep {
    pub version: u32,
    pub text_snapshot: String,
    pub score: f64,
    pub accepted: bool,
}

/// Configuration for the optimization loop
#[derive(Debug, Clone)]
pub struct SkillOptConfig {
    /// Maximum edits per iteration (textual learning rate)
    pub max_edits_per_epoch: usize,
    /// Minimum score improvement to accept (validation gate threshold)
    pub min_improvement: f64,
    /// Maximum epochs without improvement before early stop
    pub patience: usize,
    /// Fraction of tasks reserved for validation
    pub validation_split: f64,
}

impl Default for SkillOptConfig {
    fn default() -> Self {
        Self {
            max_edits_per_epoch: 3,
            min_improvement: 0.01,
            patience: 5,
            validation_split: 0.2,
        }
    }
}

/// SkillOpt optimizer engine
pub struct SkillOptimizer {
    config: SkillOptConfig,
    skills: HashMap<String, OptimizableSkill>,
}

impl SkillOptimizer {
    pub fn new(config: SkillOptConfig) -> Self {
        Self {
            config,
            skills: HashMap::new(),
        }
    }

    /// Register a skill for optimization
    pub fn register(&mut self, name: &str, initial_text: &str) {
        self.skills.insert(name.to_string(), OptimizableSkill {
            name: name.to_string(),
            current_text: initial_text.to_string(),
            version: 1,
            best_score: 0.0,
            rejected_edits: Vec::new(),
            evolution_history: vec![EvolutionStep {
                version: 1,
                text_snapshot: initial_text.to_string(),
                score: 0.0,
                accepted: true,
            }],
        });
    }

    /// Propose a bounded edit to a skill's text (no self borrow needed)
    pub fn propose_edit(
        current_text: &str,
        max_edits: usize,
        failure_patterns: &[String],
        success_patterns: &[String],
    ) -> Option<String> {
        if failure_patterns.is_empty() && success_patterns.is_empty() {
            return None;
        }

        let mut proposed = current_text.to_string();
        let mut edits = 0;

        // Add guidance from failures (max 2 additions)
        for pattern in failure_patterns.iter().take(2) {
            if edits >= max_edits { break; }
            let rule = format!("\n- {} (learned from failures)", pattern);
            if !proposed.contains(pattern) {
                proposed.push_str(&rule);
                edits += 1;
            }
        }

        // Remove contradictory rules (delete operations)
        for pattern in success_patterns.iter().take(1) {
            if edits >= max_edits { break; }
            let to_remove = format!("- {} (learned from failures)", pattern);
            proposed = proposed.replace(&to_remove, "");
            edits += 1;
        }

        if proposed != current_text {
            Some(proposed)
        } else {
            None
        }
    }

    /// Validation gate: test candidate skill, accept only if better (no self borrow needed)
    pub fn validation_gate(
        skill: &mut OptimizableSkill,
        min_improvement: f64,
        candidate_text: &str,
        candidate_score: f64,
    ) -> bool {
        let improvement = candidate_score - skill.best_score;

        if improvement >= min_improvement {
            // Accept: candidate is better
            skill.version += 1;
            let _old_text = skill.current_text.clone();
            skill.current_text = candidate_text.to_string();
            skill.best_score = candidate_score;

            skill.evolution_history.push(EvolutionStep {
                version: skill.version,
                text_snapshot: candidate_text.to_string(),
                score: candidate_score,
                accepted: true,
            });

            true
        } else {
            // Reject: store as negative feedback
            skill.rejected_edits.push(format!(
                "v{} rejected: score {} (best: {}, delta: {})",
                skill.version + 1, candidate_score, skill.best_score, improvement
            ));
            // Limit rejected memory
            if skill.rejected_edits.len() > 10 {
                skill.rejected_edits.remove(0);
            }

            skill.evolution_history.push(EvolutionStep {
                version: skill.version + 1,
                text_snapshot: candidate_text.to_string(),
                score: candidate_score,
                accepted: false,
            });

            false
        }
    }

    /// Run one epoch of optimization on a skill
    pub async fn optimize_epoch(
        &mut self,
        name: &str,
        failure_patterns: &[String],
        success_patterns: &[String],
        candidate_score: f64,
    ) -> Option<f64> {
        // Propose edit from mini-batch analysis (extract data first, then call free fn)
        let candidate = {
            let skill = self.skills.get_mut(name)?;
            let current_text = skill.current_text.clone();
            let max_edits = self.config.max_edits_per_epoch;
            Self::propose_edit(&current_text, max_edits, failure_patterns, success_patterns)
        }?;

        // Validation gate
        let accepted = {
            let skill = self.skills.get_mut(name)?;
            let min_improvement = self.config.min_improvement;
            Self::validation_gate(skill, min_improvement, &candidate, candidate_score)
        };

        if accepted {
            let skill = self.skills.get_mut(name)?;
            Some(skill.best_score)
        } else {
            None
        }
    }

    /// Get current best text for a skill
    pub fn best_text(&self, name: &str) -> Option<&str> {
        self.skills.get(name).map(|s| s.current_text.as_str())
    }

    /// Check if skill should stop optimizing (early stopping)
    pub fn should_stop(&self, name: &str) -> bool {
        if let Some(skill) = self.skills.get(name) {
            let recent_rejections = skill.evolution_history.iter()
                .rev()
                .take_while(|step| !step.accepted)
                .count();
            return recent_rejections >= self.config.patience;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_propose_adds_failure_patterns() {
        let opt = SkillOptimizer::new(SkillOptConfig::default());
        let skill = OptimizableSkill {
            name: "test".into(), current_text: "Do X.".into(),
            version: 1, best_score: 0.5, rejected_edits: vec![], evolution_history: vec![],
        };
        let candidate = opt.propose_edit(&skill,
            &["use error handling".into()],
            &[]
        );
        assert!(candidate.unwrap().contains("learned from failures"));
    }

    #[test]
    fn test_validation_gate_accepts_better() {
        let opt = SkillOptimizer::new(SkillOptConfig::default());
        let mut skill = OptimizableSkill {
            name: "test".into(), current_text: "old".into(),
            version: 1, best_score: 0.5, rejected_edits: vec![], evolution_history: vec![],
        };
        let accepted = opt.validation_gate(&mut skill, "new", 0.6);
        assert!(accepted);
        assert_eq!(skill.version, 2);
    }

    #[test]
    fn test_validation_gate_rejects_worse() {
        let opt = SkillOptimizer::new(SkillOptConfig::default());
        let mut skill = OptimizableSkill {
            name: "test".into(), current_text: "old".into(),
            version: 1, best_score: 0.8, rejected_edits: vec![], evolution_history: vec![],
        };
        let accepted = opt.validation_gate(&mut skill, "new", 0.6);
        assert!(!accepted);
        assert!(!skill.rejected_edits.is_empty());
    }
}
