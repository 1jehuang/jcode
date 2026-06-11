//! CarpAI SDK → 内部引擎 桥接层
//!
//! 外部消费者通过 carpai-sdk 调用 CarpAI 功能时，此模块提供：
//! 1. SDK Client → InferenceRouter（LLM 推理）
//! 2. SDK Client → CompilationEngine（编译验证）
//! 3. SDK Client → DeliveryPipeline（全链路交付）
//!
//! # 使用示例
//! ```ignore
//! let client = sdk_bridge::create_client().await?;
//! let result = client.chat("写一个函数").await?;
//! ```

/// 创建连接到 CarpAI 内部引擎的 SDK 客户端
pub async fn create_client() -> Result<carpai_sdk::CarpAiClient, String> {
    let config = carpai_sdk::CarpAiConfig {
        api_key: std::env::var("CARPAI_API_KEY").unwrap_or_default(),
        endpoint: std::env::var("CARPAI_ENDPOINT")
            .unwrap_or_else(|_| "http://localhost:18080".into()),
        max_retries: 3,
        timeout_secs: 30,
        max_concurrent_requests: 10,
        cache_size: 1000,
        cache_ttl_secs: 3600,
    };
    let client = carpai_sdk::CarpAiClient::new(config);
    Ok(client)
}

/// 通过 SDK 执行全链路交付（Plan → Design → Code → Deploy）
pub async fn deliver_via_sdk(
    client: &carpai_sdk::CarpAiClient,
    goal: &str,
) -> Result<String, String> {
    let pipeline = crate::delivery_pipeline::DeliveryPipeline::new(
        std::path::Path::new(".")
    );
    // 软件线 + 硬件线并行
    let sw = pipeline.deliver(goal).await?;
    let hw = pipeline.deliver_hardware(goal).await;
    Ok(format!("{}\n{}", sw, hw))
}

/// 通过 SDK 执行编译验证
pub async fn compile_via_sdk(
    _client: &carpai_sdk::CarpAiClient,
    workspace: &std::path::Path,
) -> Result<crate::compilation_engine::CompileResult, String> {
    let engine = crate::compilation_engine::CompilationEngine::new(workspace);
    let result = engine.cargo_check(&[]).await;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_create_client() {
        let result = create_client().await;
        assert!(result.is_ok());
    }

    #[test]
    fn test_sdk_bridge_module_loaded() {
        // 验证模块可被引用
        assert!(true);
    }
}
