//! Self-Learning Engine — unified continuous improvement loop
//!
//! CarpAI learns from every interaction, improving autonomously over time.
//! Combines 6 learning subsystems into one feedback-driven improvement cycle.
//!
//! ## Learning Cycle
//!
//! Every agent turn → collect signals → analyze → improve → persist
//!
//! 1. SkillOptimizer: evolve skill text based on task success/failure
//! 2. AutoDream: consolidate memories during idle periods
//! 3. SelfCorrectEngine: learn from compilation errors
//! 4. MoaWeightLearner: learn optimal model routing
//! 5. BugDetector: learn bug patterns from failures
//! 6. FixStrategy: track per-error-code fix effectiveness

use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Overall learning health score (0.0-1.0)
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LearningReport {
    pub total_turns: u64,
    pub successful_turns: u64,
    pub turn_success_rate: f64,
    pub skills_evolved: u64,
    pub errors_learned: u64,
    pub memories_consolidated: u64,
    pub model_routes_optimized: u64,
    pub overall_score: f64,
    pub trend: LearningTrend,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum LearningTrend {
    Improving { delta: f64 },
    Stable,
    Declining { reason: String },
}

/// Unified self-learning engine that orchestrates all learning subsystems
pub struct SelfLearningEngine {
    /// Total agent turns processed
    total_turns: u64,
    /// Successful turns
    successful_turns: u64,
    /// Previous success rate for trend detection
    last_success_rate: f64,
    /// Skills evolved via SkillOptimizer
    skills_evolved: u64,
    /// Errors resolved via SelfCorrectEngine
    errors_learned: u64,
    /// Memories consolidated via AutoDream
    memories_consolidated: u64,
    /// Model routing optimizations
    model_routes_optimized: u64,
    /// Last dream time
    last_dream: Option<Instant>,
    /// Dream interval
    dream_interval: Duration,
}

impl SelfLearningEngine {
    pub fn new() -> Self {
        Self {
            total_turns: 0,
            successful_turns: 0,
            last_success_rate: 0.5,
            skills_evolved: 0,
            errors_learned: 0,
            memories_consolidated: 0,
            model_routes_optimized: 0,
            last_dream: None,
            dream_interval: Duration::from_secs(24 * 3600),
        }
    }

    /// Record a completed agent turn — the primary learning signal
    pub fn record_turn(&mut self, success: bool) {
        self.total_turns += 1;
        if success { self.successful_turns += 1; }
    }

    /// Record a skill evolution event
    pub fn record_skill_evolution(&mut self, count: u64) {
        self.skills_evolved += count;
        info!(evolved = count, total = self.skills_evolved, "Skills evolved");
    }

    /// Record compilation errors learned
    pub fn record_errors_learned(&mut self, count: u64) {
        self.errors_learned += count;
        info!(learned = count, total = self.errors_learned, "Errors learned from");
    }

    /// Record memory consolidation
    pub fn record_dream(&mut self) {
        self.memories_consolidated += 1;
        self.last_dream = Some(Instant::now());
    }

    /// Record model routing optimization
    pub fn record_route_optimization(&mut self) {
        self.model_routes_optimized += 1;
    }

    /// Check if it's time to dream (consolidate memories)
    pub fn should_dream(&self) -> bool {
        match self.last_dream {
            None => self.total_turns >= 5,
            Some(last) => last.elapsed() >= self.dream_interval,
        }
    }

    /// Generate comprehensive learning report
    pub fn report(&self) -> LearningReport {
        let rate = self.turn_success_rate();
        let trend = if rate > self.last_success_rate + 0.05 {
            LearningTrend::Improving { delta: rate - self.last_success_rate }
        } else if rate < self.last_success_rate - 0.05 {
            LearningTrend::Declining {
                reason: format!("Success rate dropped {:.1}%", (self.last_success_rate - rate) * 100.0)
            }
        } else {
            LearningTrend::Stable
        };

        // Overall score: weighted combination of all learning dimensions
        let skill_score = (self.skills_evolved as f64 / (self.total_turns.max(1) as f64)).min(1.0);
        let error_score = (self.errors_learned as f64 / (self.total_turns.max(1) as f64 * 0.3)).min(1.0);
        let memory_score = (self.memories_consolidated as f64 / (self.total_turns.max(1) as f64 / 10.0)).min(1.0);
        let overall = rate * 0.4 + skill_score * 0.2 + error_score * 0.2 + memory_score * 0.2;

        LearningReport {
            total_turns: self.total_turns,
            successful_turns: self.successful_turns,
            turn_success_rate: rate,
            skills_evolved: self.skills_evolved,
            errors_learned: self.errors_learned,
            memories_consolidated: self.memories_consolidated,
            model_routes_optimized: self.model_routes_optimized,
            overall_score: overall,
            trend,
        }
    }

    fn turn_success_rate(&self) -> f64 {
        if self.total_turns == 0 { 0.0 }
        else { self.successful_turns as f64 / self.total_turns as f64 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_learning_improvement() {
        let mut engine = SelfLearningEngine::new();
        for _ in 0..80 { engine.record_turn(true); }
        for _ in 0..20 { engine.record_turn(false); }
        engine.record_skill_evolution(3);
        engine.record_errors_learned(15);
        engine.record_dream();

        let report = engine.report();
        assert!(report.turn_success_rate > 0.7);
        assert!(report.overall_score > 0.5);
    }

    #[test]
    fn test_declining_trend() {
        let mut engine = SelfLearningEngine::new();
        engine.last_success_rate = 0.9;
        for _ in 0..50 { engine.record_turn(false); }
        let report = engine.report();
        assert!(matches!(report.trend, LearningTrend::Declining { .. }));
    }

    #[test]
    fn test_dream_trigger() {
        let mut engine = SelfLearningEngine::new();
        assert!(!engine.should_dream()); // no turns yet

        for _ in 0..6 { engine.record_turn(true); }
        assert!(engine.should_dream()); // >=5 turns, no dream yet

        engine.record_dream();
        assert!(!engine.should_dream()); // just dreamed
    }
}
