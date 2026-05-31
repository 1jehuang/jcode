//! Parallax Adapter — 调用原生 GradientHQ/parallax 做分布式推理
//!
//! CarpAI 不自己实现推理引擎，而是通过此适配器调用原生 Parallax。
//! Parallax 升级 → 只需改适配器配置 → CarpAI 核心代码零改动。

use serde::{Deserialize, Serialize};

/// 原生 Parallax 适配器
pub struct ParallaxAdapter {
    /// Parallax Master 地址（如 http://办公室:9090）
    pub master_url: String,
    /// HTTP 客户端
    client: reqwest::Client,
}

/// 推理请求
#[derive(Debug, Serialize)]
struct InferRequest {
    model: String,
    prompt: String,
    max_tokens: u32,
    temperature: f64,
}

/// 推理响应
#[derive(Debug, Deserialize)]
struct InferResponse {
    text: String,
    tokens_generated: u32,
    latency_ms: u64,
}

impl ParallaxAdapter {
    pub fn new(master_url: impl Into<String>) -> Self {
        Self {
            master_url: master_url.into(),
            client: reqwest::Client::new(),
        }
    }

    /// 调用原生 Parallax 推理（Master 自动处理层分配 + 流水线）
    pub async fn infer(
        &self,
        model: &str,
        prompt: &str,
        max_tokens: u32,
        temperature: f64,
    ) -> Result<String, String> {
        let req = InferRequest {
            model: model.to_string(),
            prompt: prompt.to_string(),
            max_tokens,
            temperature,
        };

        let url = format!("{}/infer", self.master_url.trim_end_matches('/'));
        let resp = self.client
            .post(&url)
            .json(&req)
            .timeout(std::time::Duration::from_secs(300))
            .send()
            .await
            .map_err(|e| format!("Parallax unreachable: {}", e))?;

        if !resp.status().is_success() {
            return Err(format!("Parallax HTTP {}", resp.status()));
        }

        let result: InferResponse = resp
            .json()
            .await
            .map_err(|e| format!("Parallax response parse: {}", e))?;

        tracing::info!(
            tokens = result.tokens_generated,
            latency_ms = result.latency_ms,
            "Parallax inference complete"
        );

        Ok(result.text)
    }

    /// 健康检查：Parallax 是否可达
    pub async fn health(&self) -> bool {
        self.client
            .get(format!("{}/health", self.master_url))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }
}
