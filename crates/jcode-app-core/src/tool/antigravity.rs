//! Delegate complete tasks to the official Antigravity agent, not its model API.
use super::{Tool, ToolContext, ToolOutput};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub struct AntigravityTool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    prompt: String,
    #[serde(default = "default_timeout")]
    timeout_secs: u64,
    #[serde(default, rename = "intent")]
    _intent: Option<String>,
}

fn default_timeout() -> u64 {
    600
}

impl Input {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.prompt.trim().is_empty(),
            "prompt must contain a complete task"
        );
        ensure!(self.prompt.len() <= 128 * 1024, "prompt exceeds 128 KiB");
        ensure!(
            (1..=3600).contains(&self.timeout_secs),
            "timeout_secs must be between 1 and 3600"
        );
        Ok(())
    }
}

#[async_trait]
impl Tool for AntigravityTool {
    fn name(&self) -> &str {
        "antigravity"
    }
    fn description(&self) -> &str {
        "Delegate a complete task to the official Antigravity agent via ACP (agy acp). Uses its own tools, settings, and login, not Jcode OAuth or model inference. Requires agy installed and signed in. Permission requests are declined, never auto-approved."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object", "additionalProperties":false,
            "properties":{
                "intent":super::intent_schema_property(),
                "prompt":{"type":"string","description":"Complete task for the Antigravity agent, which may modify files using its configured permissions."},
                "timeout_secs":{"type":"integer","minimum":1,"maximum":3600,"default":600}
            },"required":["prompt"]})
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let params: Input = serde_json::from_value(input)?;
        params.validate()?;
        let cwd = ctx.working_dir.clone().unwrap_or(std::env::current_dir()?);
        let cwd = tokio::fs::canonicalize(&cwd)
            .await
            .context("Resolve Antigravity working directory")?;
        ensure!(
            cwd.is_dir(),
            "Antigravity working directory must be a directory"
        );
        let cancelled = async {
            match &ctx.graceful_shutdown_signal {
                Some(signal) => signal.notified().await,
                None => std::future::pending::<()>().await,
            }
        };
        let result = tokio::select! {
            biased;
            _ = cancelled => anyhow::bail!("Antigravity task cancelled. Changes already made by its agent are not rolled back."),
            result = tokio::time::timeout(Duration::from_secs(params.timeout_secs), super::antigravity_acp_transport::run_task(&params.prompt, &cwd)) => {
                result.context("Antigravity task timed out. Changes already made by its agent are not rolled back.")??
            }
        };
        Ok(ToolOutput::new(result).with_title("Antigravity ACP task"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn already_cancelled_task_does_not_launch_cli() {
        let signal = jcode_agent_runtime::InterruptSignal::new();
        signal.fire();
        let ctx = ToolContext {
            session_id: "acp-cancel-test".into(),
            message_id: "test".into(),
            tool_call_id: "test".into(),
            working_dir: Some(std::env::current_dir().unwrap()),
            stdin_request_tx: None,
            graceful_shutdown_signal: Some(signal),
            execution_mode: super::super::ToolExecutionMode::Direct,
        };
        let error = AntigravityTool
            .execute(json!({"prompt":"Never run this"}), ctx)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("task cancelled"));
    }

    #[test]
    fn task_input_is_bounded_and_not_a_model_proxy() {
        let params: Input =
            serde_json::from_value(json!({"prompt":"Review this project"})).unwrap();
        assert_eq!(params.timeout_secs, 600);
        assert!(params.validate().is_ok());
        for input in [
            json!({"prompt":" "}),
            json!({"prompt":"task","timeout_secs":0}),
            json!({"prompt":"task","timeout_secs":3601}),
        ] {
            assert!(
                serde_json::from_value::<Input>(input)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
        assert!(
            serde_json::from_value::<Input>(json!({"prompt":"task","model":"gemini","tools":[]}))
                .is_err()
        );
        let tool = AntigravityTool;
        assert_eq!(tool.name(), "antigravity");
        assert_eq!(tool.parameters_schema()["additionalProperties"], false);
    }
}
