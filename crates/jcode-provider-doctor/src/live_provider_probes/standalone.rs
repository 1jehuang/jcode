//! Standalone probes retain stage evidence without requiring a doctor report.
use super::*;
use jcode_base::live_tests::LiveVerificationStage;

pub async fn run_live_openai_compatible_smoke(
    profile: OpenAiCompatibleProfile,
    api_key: &str,
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    openai_compatible_smoke(Probe::default(), profile, api_key, model).await
}

pub async fn run_live_openai_compatible_stream_smoke(
    profile: OpenAiCompatibleProfile,
    api_key: &str,
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    openai_compatible_stream_smoke(Probe::default(), profile, api_key, model).await
}

pub async fn run_live_openai_compatible_tool_smoke(
    profile: OpenAiCompatibleProfile,
    api_key: &str,
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    openai_compatible_tool_smoke(Probe::default(), profile, api_key, model).await
}

pub async fn run_live_claude_native_smoke(model: &str) -> anyhow::Result<LiveVerificationStage> {
    claude_native_smoke(Probe::default(), model).await
}

pub async fn run_live_claude_native_stream_smoke(
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    claude_native_stream_smoke(Probe::default(), model).await
}

pub async fn run_live_claude_native_tool_smoke(
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    claude_native_tool_smoke(Probe::default(), model).await
}

pub async fn run_live_claude_native_reasoning_smoke(
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    claude_native_reasoning_smoke(Probe::default(), model).await
}

pub async fn run_live_antigravity_native_smoke(
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    antigravity_native_smoke(Probe::default(), model).await
}

pub async fn run_live_antigravity_native_stream_smoke(
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    antigravity_native_stream_smoke(Probe::default(), model).await
}

pub async fn run_live_antigravity_native_tool_smoke(
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    antigravity_native_tool_smoke(Probe::default(), model).await
}

pub async fn run_live_antigravity_native_reasoning_smoke(
    model: &str,
) -> anyhow::Result<LiveVerificationStage> {
    antigravity_native_reasoning_smoke(Probe::default(), model).await
}

pub async fn run_live_native_provider_smoke(
    provider: &dyn Provider,
    model: &str,
    label: &str,
) -> anyhow::Result<LiveVerificationStage> {
    native_provider_smoke(Probe::default(), provider, model, label).await
}

pub async fn run_live_native_provider_stream_smoke(
    provider: &dyn Provider,
    model: &str,
    label: &str,
) -> anyhow::Result<LiveVerificationStage> {
    native_provider_stream_smoke(Probe::default(), provider, model, label).await
}

pub async fn run_live_native_provider_reasoning_smoke(
    provider: &dyn Provider,
    model: &str,
    label: &str,
) -> anyhow::Result<LiveVerificationStage> {
    native_provider_reasoning_smoke(Probe::default(), provider, model, label).await
}

pub async fn run_live_native_provider_tool_smoke(
    provider: &dyn Provider,
    model: &str,
    label: &str,
) -> anyhow::Result<LiveVerificationStage> {
    native_provider_tool_smoke(Probe::default(), provider, model, label).await
}
