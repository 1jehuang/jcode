//! Local clock for Persistent when the provider cannot use the hosted tool.
use super::{Tool, ToolContext, ToolOutput};
use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use serde_json::{Value, json};

pub(crate) struct Clock;

#[async_trait]
impl Tool for Clock {
    fn name(&self) -> &str {
        "clock"
    }
    fn model_visible(&self) -> bool {
        false
    }
    fn description(&self) -> &str {
        "Read current UTC time (curr_time) or wait briefly (sleep, duration_ms 1-60000) and return UTC time. Only wait when the task requires it."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object","properties":{
            "action":{"type":"string","enum":["curr_time","sleep"]},
            "duration_ms":{"type":"integer","minimum":1,"maximum":60000}
        },"required":["action"],"additionalProperties":false})
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        match input["action"].as_str() {
            Some("curr_time") => (),
            Some("sleep") => {
                let ms = input["duration_ms"].as_u64().unwrap_or(0);
                ensure!((1..=60000).contains(&ms), "duration_ms must be 1-60000");
                let wait = tokio::time::sleep(std::time::Duration::from_millis(ms));
                if let Some(stop) = ctx.graceful_shutdown_signal {
                    tokio::select! {
                        _ = stop.notified() => bail!("Clock interrupted"),
                        _ = wait => (),
                    }
                } else {
                    wait.await;
                }
            }
            _ => bail!("Expected curr_time or sleep"),
        }
        Ok(ToolOutput::new(chrono::Utc::now().to_rfc3339()))
    }
}

#[cfg(test)]
#[tokio::test]
async fn persistent_clock_bounds_waits_and_reports_utc() {
    let ctx = || ToolContext {
        session_id: "test".into(),
        message_id: "test".into(),
        tool_call_id: "time".into(),
        working_dir: None,
        stdin_request_tx: None,
        decision_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: super::ToolExecutionMode::Direct,
    };
    assert!(!Clock.model_visible());
    for input in [
        json!({"action":"curr_time"}),
        json!({"action":"sleep","duration_ms":1}),
    ] {
        let result = Clock.execute(input, ctx()).await.unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(&result.output).is_ok());
    }
    for ms in [0, 60001] {
        assert!(
            Clock
                .execute(json!({"action":"sleep","duration_ms":ms}), ctx())
                .await
                .is_err()
        );
    }
}
