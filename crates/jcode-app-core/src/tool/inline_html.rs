//! A preview is the successful top-level tool input, not a separate HTML event.
use super::{Tool, ToolContext, ToolOutput};
use anyhow::{Result, ensure};
use async_trait::async_trait;
use serde_json::{Value, json};

pub(crate) const NAME: &str = "inline_html";
const MAX_BYTES: usize = 256 * 1024;

pub(crate) fn advertised(client: Option<&str>) -> bool {
    client.is_some_and(|name| name.split('/').any(|part| part == "inline_html_v1"))
}

// Neither the shared agent nor its locked tool prefix owns this capability.
tokio::task_local! {
    pub(crate) static ISSUER: Option<String>;
}

pub(crate) fn enabled(session: &str) -> bool {
    ISSUER
        .try_with(|id| id.as_deref() == Some(session))
        .unwrap_or(false)
}

// Capture before spawning. Nested batch/codemode calls do not get a renderer.
pub(crate) fn for_call<F: std::future::Future>(
    session: &str,
    name: &str,
    work: F,
) -> impl std::future::Future<Output = F::Output> + use<F> {
    let issuer = (name == NAME && enabled(session)).then(|| session.to_owned());
    ISSUER.scope(issuer, work)
}

pub(crate) struct InlineHtml;

#[async_trait]
impl Tool for InlineHtml {
    fn name(&self) -> &str {
        NAME
    }
    fn description(&self) -> &str {
        "Show a self-contained interactive HTML preview inline. Use a top-level call, not batch or codemode. Include CSS and JavaScript inline, without external resources."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object","additionalProperties":false,"properties":{
            "title":{"type":"string","minLength":1},
            "html":{"type":"string","minLength":1,"maxLength":MAX_BYTES,"description":"Self-contained HTML, at most 256 KiB UTF-8."}
        },"required":["title","html"]})
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        ensure!(
            enabled(&ctx.session_id),
            "Client does not support inline previews"
        );
        for key in ["title", "html"] {
            ensure!(
                input[key].as_str().is_some_and(|s| !s.trim().is_empty()),
                "{key} must be a nonempty string"
            );
        }
        ensure!(
            input["html"].as_str().unwrap().len() <= MAX_BYTES,
            "html exceeds 256 KiB"
        );
        Ok(ToolOutput::new("Interactive preview ready."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inline_html_exact_token() {
        assert!(advertised(Some("jcode-ios/2/inline_html_v1")));
        assert!(advertised(Some(
            "jcode-desktop-panel/1/inline_html_v1/more"
        )));
        for name in [
            None,
            Some("ios/inline_html_v10"),
            Some("ios/not_inline_html_v1"),
            Some("ios/INLINE_HTML_V1"),
        ] {
            assert!(!advertised(name));
        }
    }

    async fn invoke(input: Value) -> Result<ToolOutput> {
        let ctx = ToolContext {
            session_id: "preview-test".into(),
            message_id: "msg".into(),
            tool_call_id: uuid::Uuid::new_v4().to_string(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
        };
        tokio::spawn(for_call("preview-test", NAME, async move {
            super::super::Registry::empty()
                .execute(NAME, input, ctx)
                .await
        }))
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn inline_html_dispatch_and_validation() {
        let input = json!({"title":"Plot","html":"é".repeat(MAX_BYTES/2)});
        ISSUER
            .scope(Some("preview-test".into()), async {
                assert_eq!(
                    invoke(input.clone()).await.unwrap().output,
                    "Interactive preview ready."
                );
                for invalid in [
                    json!({"title":"Plot","html":"é".repeat(MAX_BYTES/2+1)}),
                    json!({"html":"x"}),
                    json!({"title":"x"}),
                    json!({"title":false,"html":"x"}),
                    json!({"title":"x","html":3}),
                    json!({"title":"x","html":" "}),
                ] {
                    assert!(invoke(invalid).await.is_err());
                }
            })
            .await;
        assert!(invoke(input).await.is_err());
    }
}
