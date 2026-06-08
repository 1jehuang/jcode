//! 性能仪表盘 — 12 指标实时显示
//!
//! 调用 CarpAI Server 的 get_performance_stats

use carpai_grpc_client::CarpAiClient;
use serde::Deserialize;
use tracing::info;

#[derive(Debug, Deserialize, Default)]
pub struct PerfSnapshot {
    pub ttft_ms: u64,
    pub tokens_per_file: f64,
    pub index_latency_ms: f64,
    pub compile_rate: f64,
    pub overall_score: u8,
    pub streaming_speedup: f64,
    pub model_switch_count: u64,
    pub peak_memory_mb: f64,
}

pub struct PerfPanel {
    client: CarpAiClient,
    pub latest: PerfSnapshot,
}

impl PerfPanel {
    pub fn new(server_addr: &str) -> Self {
        Self { client: CarpAiClient::new(server_addr), latest: PerfSnapshot::default() }
    }

    pub async fn refresh(&mut self) -> anyhow::Result<&PerfSnapshot> {
        let json = self.client.get_performance_stats().await?;
        if let Ok(stats) = serde_json::from_str::<PerfSnapshot>(&json) {
            self.latest = stats;
        }
        info!("PerfPanel: score={}", self.latest.overall_score);
        Ok(&self.latest)
    }

    pub fn summary(&self) -> String {
        format!(
            "TTFT: {}ms | Token/File: {:.0}K | Index: {:.0}ms | Compile: {:.0}% | Score: {}/100",
            self.latest.ttft_ms,
            self.latest.tokens_per_file / 1000.0,
            self.latest.index_latency_ms,
            self.latest.compile_rate * 100.0,
            self.latest.overall_score,
        )
    }
}
