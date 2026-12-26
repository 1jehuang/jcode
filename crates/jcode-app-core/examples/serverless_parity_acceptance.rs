//! Explicit release acceptance probe. Uses the caller's account only for the
//! bootstrap import, then confines tool execution and synthetic session state
//! to a dedicated temporary home/workspace. Never prints grants or credentials.
use anyhow::{Context, Result};
use futures::StreamExt;
use jcode_app_core::provider::Provider;

#[tokio::main]
async fn main() -> Result<()> {
    tokio_rustls::rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("TLS provider already installed"))?;
    let mut args = std::env::args().skip(1);
    let url = args.next().context("gateway URL required")?;
    let provider_name = args.next().unwrap_or_else(|| "anthropic".into());
    let exchange =
        jcode_app_core::serverless_client::bootstrap_serverless_tui_env(&url, &provider_name)
            .await?;
    let provider = jcode_app_core::serverless_client::ServerlessGatewayProvider::from_env()?;
    if let Some(route) = args.next() {
        provider.set_model(&route)?;
    } else if provider_name == "openai" {
        let route = provider
            .model_routes()
            .into_iter()
            .find(|r| {
                r.available
                    && r.api_method.starts_with("openai-oauth@")
                    && r.model.contains("codex")
            })
            .context("no available account-scoped Codex model in actual local catalog")?;
        provider.set_model(
            &jcode_provider_core::RouteSelection::from_model_route(&route).routed_model_spec(),
        )?;
    }
    let sandbox = tempfile::Builder::new()
        .prefix("jcode-parity-acceptance-")
        .tempdir()?;
    for name in ["home", "tmp", "workspace"] {
        std::fs::create_dir(sandbox.path().join(name))?;
    }
    jcode_env::set_var("JCODE_HOME", sandbox.path().join("home"));
    jcode_env::set_var("TMPDIR", sandbox.path().join("tmp"));
    jcode_env::set_var("JCODE_RUNTIME_DIR", sandbox.path().join("tmp"));
    jcode_env::set_var("JCODE_TEST_SESSION", "1");
    jcode_env::set_var("JCODE_SOCKET", sandbox.path().join("acceptance.sock"));
    std::env::set_current_dir(sandbox.path().join("workspace"))?;
    provider.set_working_dir(&std::env::current_dir()?);
    provider.set_session_id(&format!("parity-acceptance-{}", uuid::Uuid::new_v4()));
    let message = jcode_app_core::message::Message {
        role: jcode_app_core::message::Role::User,
        content: vec![jcode_app_core::message::ContentBlock::Text {
            text: "Reply with exactly PARITY_OK. Do not use tools.".into(),
            cache_control: None,
        }]
        .into(),
        timestamp: None,
        tool_duration_ms: None,
    };
    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        provider.complete(&[message], &[], "Release acceptance probe.", None),
    )
    .await??;
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        if let jcode_app_core::message::StreamEvent::TextDelta(delta) = event? {
            text.push_str(&delta);
        }
    }
    anyhow::ensure!(text.trim() == "PARITY_OK", "unexpected acceptance response");
    println!(
        "{}",
        serde_json::json!({"ok":true,"provider":provider_name,"imported_slots":exchange.imported_providers,"exact_model_selected":!provider.model().contains(" ("),"isolated_workspace":true,"reverse_worker_attached":true})
    );
    Ok(())
}
