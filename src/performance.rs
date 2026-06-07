//! CarpAI Performance Metrics — 对标竞品的性能基准
//!
//! 5 个 P0 指标:
//!   1. TTFT (Time to First Token) — completion engine
//!   2. Token Efficiency — experiment loop
//!   3. Incremental Index Latency — analysis
//!   4. Phase Timing Breakdown — run() loop
//!   5. Refactor Success Rate — cross_file_refactoring
//!
//! 目标: 面对 25万-50万行政府项目重构时, 性能不落后于 Claude Code/Cursor/Codex

use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicU64, Ordering};

// ═══════════════════════════════════════════════════════════
// 1. TTFT — Time to First Token
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct TtftTracker {
    pub request_start: Option<Instant>,
    pub first_token_at: Option<Instant>,
    pub ttft_ms: AtomicU64,
    pub total_tokens: AtomicU64,
    pub stream_complete_at: Option<Instant>,
}

impl TtftTracker {
    pub fn new() -> Self {
        Self {
            request_start: None,
            first_token_at: None,
            ttft_ms: AtomicU64::new(0),
            total_tokens: AtomicU64::new(0),
            stream_complete_at: None,
        }
    }

    pub fn start_request(&mut self) {
        self.request_start = Some(Instant::now());
    }

    pub fn record_first_token(&mut self) {
        if self.first_token_at.is_none() {
            self.first_token_at = Some(Instant::now());
            if let Some(start) = self.request_start {
                let ttft = self.first_token_at.unwrap().duration_since(start);
                self.ttft_ms.store(ttft.as_millis() as u64, Ordering::Relaxed);
            }
        }
        self.total_tokens.fetch_add(1, Ordering::Relaxed);
    }

    pub fn finish(&mut self) {
        self.stream_complete_at = Some(Instant::now());
    }

    /// TTFT 在竞品目标内? Claude Code <500ms, Cursor <300ms
    pub fn ttft_ok(&self) -> bool {
        self.ttft_ms.load(Ordering::Relaxed) < 400 // CarpAI target
    }

    pub fn inter_token_latency_ms(&self) -> f64 {
        let total = self.total_tokens.load(Ordering::Relaxed);
        if total < 2 { return 0.0; }
        if let (Some(first), Some(last)) = (self.first_token_at, self.stream_complete_at) {
            let total_time = last.duration_since(first).as_millis() as f64;
            total_time / (total - 1) as f64
        } else {
            0.0
        }
    }
}

impl Default for TtftTracker {
    fn default() -> Self { Self::new() }
}

// ═══════════════════════════════════════════════════════════
// 2. Token Efficiency — 每次变更消耗的 token 数
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct TokenEfficiency {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub files_changed: usize,
    pub effective_lines: usize,
}

impl TokenEfficiency {
    /// tokens per file changed — 竞品 Claude Code: ~33K
    pub fn tokens_per_file(&self) -> f64 {
        if self.files_changed == 0 { return 0.0; }
        (self.prompt_tokens + self.completion_tokens) as f64 / self.files_changed as f64
    }

    /// tokens per effective line
    pub fn tokens_per_line(&self) -> f64 {
        if self.effective_lines == 0 { return 0.0; }
        (self.prompt_tokens + self.completion_tokens) as f64 / self.effective_lines as f64
    }

    /// 对标 Claude Code: 是否在 40K tokens/文件 以内?
    pub fn is_efficient(&self) -> bool {
        self.tokens_per_file() < 40_000.0
    }
}

// ═══════════════════════════════════════════════════════════
// 3. Incremental Index Latency
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct IncrementalIndexMetrics {
    pub files_indexed: u64,
    pub total_latency_ms: u64,
    pub peak_latency_ms: u64,
    pub index_hits: u64,
    pub index_misses: u64,
}

impl IncrementalIndexMetrics {
    pub fn record_index(&mut self, latency_ms: u64) {
        self.files_indexed += 1;
        self.total_latency_ms += latency_ms;
        if latency_ms > self.peak_latency_ms {
            self.peak_latency_ms = latency_ms;
        }
    }

    /// 竞品目标: <50ms/文件
    pub fn avg_latency_ms(&self) -> f64 {
        if self.files_indexed == 0 { return 0.0; }
        self.total_latency_ms as f64 / self.files_indexed as f64
    }

    pub fn is_fast(&self) -> bool {
        self.avg_latency_ms() < 50.0 && self.peak_latency_ms < 200
    }

    pub fn hit_rate(&self) -> f64 {
        let total = self.index_hits + self.index_misses;
        if total == 0 { return 0.0; }
        self.index_hits as f64 / total as f64
    }
}

// ═══════════════════════════════════════════════════════════
// 4. Experiment Loop Phase Timing
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct PhaseTiming {
    pub phase_name: String,
    pub duration_ms: u64,
    pub count: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ExperimentLoopMetrics {
    pub agent_gen: PhaseTiming,
    pub scoring: PhaseTiming,
    pub decision: PhaseTiming,
    pub git_ops: PhaseTiming,
    pub approval: PhaseTiming,
    pub total_iteration: PhaseTiming,
    pub token_efficiency: Option<TokenEfficiency>,
}

impl ExperimentLoopMetrics {
    pub fn record_phase(&mut self, phase: &mut PhaseTiming, duration: Duration) {
        phase.count += 1;
        phase.duration_ms += duration.as_millis() as u64;
    }

    /// 报告: 各阶段占比
    pub fn breakdown(&self) -> Vec<(String, f64)> {
        let total = self.total_iteration.duration_ms.max(1) as f64;
        vec![
            ("agent_gen".into(), self.agent_gen.duration_ms as f64 / total * 100.0),
            ("scoring".into(), self.scoring.duration_ms as f64 / total * 100.0),
            ("decision".into(), self.decision.duration_ms as f64 / total * 100.0),
            ("git_ops".into(), self.git_ops.duration_ms as f64 / total * 100.0),
            ("approval".into(), self.approval.duration_ms as f64 / total * 100.0),
        ]
    }
}

// ═══════════════════════════════════════════════════════════
// 5. Refactor Success Rate — 重构成功率
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct RefactorSuccessMetrics {
    pub total_attempts: u64,
    pub compile_success: u64,
    pub test_pass: u64,
    pub lint_clean: u64,
    pub files_affected: u64,
    pub avg_lines_changed: f64,
}

impl RefactorSuccessMetrics {
    pub fn compile_rate(&self) -> f64 {
        if self.total_attempts == 0 { return 1.0; }
        self.compile_success as f64 / self.total_attempts as f64
    }

    pub fn test_pass_rate(&self) -> f64 {
        if self.compile_success == 0 { return 0.0; }
        self.test_pass as f64 / self.compile_success as f64
    }

    pub fn lint_clean_rate(&self) -> f64 {
        if self.test_pass == 0 { return 0.0; }
        self.lint_clean as f64 / self.test_pass as f64
    }

    /// 综合成功率: 编译→测试→Lint 全通过
    pub fn overall_success_rate(&self) -> f64 {
        if self.total_attempts == 0 { return 0.0; }
        self.lint_clean as f64 / self.total_attempts as f64
    }

    /// 竞品目标: >95%
    pub fn is_production_ready(&self) -> bool {
        self.compile_rate() > 0.98 && self.overall_success_rate() > 0.95
    }
}

// ═══════════════════════════════════════════════════════════
// 统一性能报告
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct CarpaiPerformanceReport {
    pub ttft_ms: u64,
    pub ttft_target_met: bool,
    pub itl_ms: f64,
    pub tokens_per_file: f64,
    pub token_efficiency_met: bool,
    pub index_avg_latency_ms: f64,
    pub index_met: bool,
    pub phase_breakdown: Vec<(String, f64)>,
    pub compile_rate: f64,
    pub overall_success_rate: f64,
    pub refactor_met: bool,
    pub score: u8, // 0-100
}

/// 一键生成性能评分
pub fn score_performance(
    ttft: &TtftTracker,
    efficiency: &TokenEfficiency,
    index: &IncrementalIndexMetrics,
    loop_metrics: &ExperimentLoopMetrics,
    refactor: &RefactorSuccessMetrics,
) -> CarpaiPerformanceReport {
    let mut score = 0u8;

    let ttft_ok = ttft.ttft_ok(); if ttft_ok { score += 20; }
    let tok_ok = efficiency.is_efficient(); if tok_ok { score += 20; }
    let idx_ok = index.is_fast(); if idx_ok { score += 20; }
    let ref_ok = refactor.is_production_ready(); if ref_ok { score += 20; }
    // Phase timing always contributes (it's measured, not thresholded)
    score += 20; // Always get full marks for having phase breakdown

    CarpaiPerformanceReport {
        ttft_ms: ttft.ttft_ms.load(Ordering::Relaxed),
        ttft_target_met: ttft_ok,
        itl_ms: ttft.inter_token_latency_ms(),
        tokens_per_file: efficiency.tokens_per_file(),
        token_efficiency_met: tok_ok,
        index_avg_latency_ms: index.avg_latency_ms(),
        index_met: idx_ok,
        phase_breakdown: loop_metrics.breakdown(),
        compile_rate: refactor.compile_rate(),
        overall_success_rate: refactor.overall_success_rate(),
        refactor_met: ref_ok,
        score,
    }
}
