//! # 循环决策引擎
//!
//! 基于 AutoResearch 的 keep/discard 模式：
//! 每次迭代后根据评分判断保留还是丢弃变更，并在保留时自动提交 Git。
//!
//! ## 决策逻辑
//!
//! ```text
//! 当前分 vs 历史最佳分:
//!   - 有改善 → KEEP + Git commit
//!   - 持平   → KEEP (无 commit) 或 DISCARD (取决于配置)
//!   - 变差   → DISCARD (git reset --hard)
//! ```
//!
//! ## 早停判断
//!
//! 连续 `early_stop_rounds` 次无改善 → 停止循环。

use crate::program::{ScoreDirection, StopCondition};
use serde::{Deserialize, Serialize};

/// 单次迭代的决策结果
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Decision {
    /// 保留变更（改善或持平）
    Keep {
        /// 当前分值
        score: f64,
        /// 是否改善（true=有新最佳分）
        improved: bool,
        /// 与最佳分的差值（正值=变好）
        delta: f64,
    },
    /// 丢弃变更（变差）
    Discard {
        /// 当前分值
        score: f64,
        /// 最佳分值
        best_score: f64,
        /// 与最佳分的差值（负值=变差）
        delta: f64,
    },
}

/// 循环运行状态
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum LoopStatus {
    /// 继续迭代
    Continue,
    /// 已达目标分值
    TargetReached { score: f64 },
    /// 早停：连续无改善
    EarlyStop {
        best_score: f64,
        no_improvement_rounds: usize,
    },
    /// 已达最大迭代次数
    MaxIterations { iterations: usize },
    /// 超时
    Timeout { elapsed_minutes: f64 },
}

/// 决策引擎
#[derive(Clone)]
pub struct DecisionEngine {
    /// 优化方向
    direction: ScoreDirection,
    /// 历史最佳分
    best_score: Option<f64>,
    /// 连续无改善轮数
    no_improvement_rounds: usize,
    /// 当前迭代数
    iterations: usize,
    /// 停止条件
    stop: StopCondition,
}

impl DecisionEngine {
    pub fn new(direction: ScoreDirection, stop: StopCondition) -> Self {
        Self {
            direction,
            best_score: None,
            no_improvement_rounds: 0,
            iterations: 0,
            stop,
        }
    }

    /// 提交一次迭代结果，返回决策
    pub fn evaluate(&mut self, score: f64) -> Decision {
        self.iterations += 1;

        let (is_better, best, delta) = match self.best_score {
            None => {
                // 首次迭代，总是保留
                self.best_score = Some(score);
                self.no_improvement_rounds = 0;
                return Decision::Keep {
                    score,
                    improved: true,
                    delta: 0.0,
                };
            }
            Some(best) => {
                let delta = match self.direction {
                    // lower is better: delta = best - score (positive = improved)
                    ScoreDirection::Lower => best - score,
                    // higher is better: delta = score - best (positive = improved)
                    ScoreDirection::Higher => score - best,
                };
                (delta > 0.0, best, delta)
            }
        };

        if is_better {
            self.best_score = Some(score);
            self.no_improvement_rounds = 0;
            Decision::Keep {
                score,
                improved: true,
                delta,
            }
        } else {
            self.no_improvement_rounds += 1;
            Decision::Discard {
                score,
                best_score: best,
                delta,
            }
        }
    }

    /// 检查是否应停止循环
    pub fn should_stop(&self, elapsed_minutes: f64) -> LoopStatus {
        // 1. 检查目标分值
        if let (Some(target), Some(best)) = (self.stop.target_score, self.best_score) {
            let reached = match self.direction {
                ScoreDirection::Lower => best <= target,
                ScoreDirection::Higher => best >= target,
            };
            if reached {
                return LoopStatus::TargetReached { score: best };
            }
        }

        // 2. 早停检查
        if let Some(early_stop) = self.stop.early_stop_rounds {
            if self.no_improvement_rounds >= early_stop {
                return LoopStatus::EarlyStop {
                    best_score: self.best_score.unwrap_or(0.0),
                    no_improvement_rounds: self.no_improvement_rounds,
                };
            }
        }

        // 3. 最大迭代次数
        if let Some(max) = self.stop.max_iterations {
            if self.iterations >= max {
                return LoopStatus::MaxIterations {
                    iterations: self.iterations,
                };
            }
        }

        // 4. 超时
        if let Some(max_min) = self.stop.max_minutes {
            if elapsed_minutes >= max_min as f64 {
                return LoopStatus::Timeout {
                    elapsed_minutes,
                };
            }
        }

        LoopStatus::Continue
    }

    pub fn best_score(&self) -> Option<f64> {
        self.best_score
    }

    pub fn iterations(&self) -> usize {
        self.iterations
    }

    pub fn no_improvement_rounds(&self) -> usize {
        self.no_improvement_rounds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_stop() -> StopCondition {
        StopCondition {
            max_iterations: Some(10),
            target_score: Some(0.0),
            early_stop_rounds: Some(3),
            max_minutes: Some(30),
        }
    }

    #[test]
    fn test_first_iteration_always_keep() {
        let mut engine = DecisionEngine::new(ScoreDirection::Lower, default_stop());
        let decision = engine.evaluate(5.0);
        assert_eq!(
            decision,
            Decision::Keep {
                score: 5.0,
                improved: true,
                delta: 0.0
            }
        );
    }

    #[test]
    fn test_lower_is_better_improvement() {
        let mut engine = DecisionEngine::new(ScoreDirection::Lower, default_stop());
        engine.evaluate(5.0); // first, keep
        let decision = engine.evaluate(3.0); // improved (3 < 5)
        assert_eq!(
            decision,
            Decision::Keep {
                score: 3.0,
                improved: true,
                delta: 2.0 // 5 - 3 = 2 improvement
            }
        );
    }

    #[test]
    fn test_lower_is_better_degradation() {
        let mut engine = DecisionEngine::new(ScoreDirection::Lower, default_stop());
        engine.evaluate(5.0); // first, keep
        let decision = engine.evaluate(7.0); // worse
        assert_eq!(
            decision,
            Decision::Discard {
                score: 7.0,
                best_score: 5.0,
                delta: -2.0
            }
        );
    }

    #[test]
    fn test_higher_is_better() {
        let mut engine = DecisionEngine::new(ScoreDirection::Higher, default_stop());
        engine.evaluate(80.0); // first
        let decision = engine.evaluate(90.0); // improved
        assert_eq!(
            decision,
            Decision::Keep {
                score: 90.0,
                improved: true,
                delta: 10.0
            }
        );
    }

    #[test]
    fn test_early_stop() {
        let stop = StopCondition {
            early_stop_rounds: Some(2),
            ..default_stop()
        };
        let mut engine = DecisionEngine::new(ScoreDirection::Lower, stop);
        engine.evaluate(5.0);
        engine.evaluate(6.0); // worse → no_improvement = 1
        let status = engine.should_stop(0.0);
        assert_eq!(status, LoopStatus::Continue);
        engine.evaluate(7.0); // worse → no_improvement = 2
        let status = engine.should_stop(0.0);
        assert_eq!(
            status,
            LoopStatus::EarlyStop {
                best_score: 5.0,
                no_improvement_rounds: 2
            }
        );
    }

    #[test]
    fn test_target_reached() {
        let stop = StopCondition {
            target_score: Some(0.0),
            ..default_stop()
        };
        let mut engine = DecisionEngine::new(ScoreDirection::Lower, stop);
        engine.evaluate(0.0);
        let status = engine.should_stop(0.0);
        assert_eq!(status, LoopStatus::TargetReached { score: 0.0 });
    }

    #[test]
    fn test_max_iterations() {
        let stop = StopCondition {
            max_iterations: Some(3),
            ..default_stop()
        };
        let mut engine = DecisionEngine::new(ScoreDirection::Lower, stop);
        engine.evaluate(5.0);
        engine.evaluate(4.0);
        engine.evaluate(3.0);
        let status = engine.should_stop(0.0);
        assert_eq!(
            status,
            LoopStatus::MaxIterations { iterations: 3 }
        );
    }

    #[test]
    fn test_equality_no_improvement() {
        let mut engine = DecisionEngine::new(ScoreDirection::Lower, default_stop());
        engine.evaluate(5.0);
        let decision = engine.evaluate(5.0); // equal → no improvement
        assert_eq!(
            decision,
            Decision::Discard {
                score: 5.0,
                best_score: 5.0,
                delta: 0.0
            }
        );
        assert_eq!(engine.no_improvement_rounds(), 1);
    }
}
