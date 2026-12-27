//! Lossless native-message transport, without synthetic role delimiters.

use crate::message::{ContentBlock, Message, Role};
use anyhow::{Result, ensure};
use jcode_serverless::gateway::TurnContext;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProgressMode {
    Stream,
    LegacyPoll,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct TurnSupport {
    pub progress: ProgressMode,
    pub sandbox: bool,
    pub continuity: bool,
}

pub(super) fn apply_tool_scope(
    context: &mut TurnContext,
    session: &str,
    worker: Option<&dyn crate::provider::Provider>,
) -> Result<()> {
    let sdk = crate::tool::sdk::config(session);
    context.jarvis = sdk.as_ref().and_then(crate::jarvis_voice::mode);
    context.tool_scope =
        crate::tool::hosted_tool_scope(session, &crate::config::config().tools, sdk.as_ref())?;
    let Some(scope) = &context.tool_scope else {
        return Ok(());
    };
    if !scope.permits("speak") {
        context.jarvis = None;
    }
    // A native SDK may run the loop but still return every tool call to Jcode.
    ensure!(
        !context.worker_owns_loop
            && (!context.worker_handles_tools
                || worker.and_then(|p| p.native_result_sender()).is_some()),
        "This provider cannot enforce serverless tool restrictions. Choose a provider that runs tools through Jcode. No inference request was sent."
    );
    Ok(())
}

/// Old gateways accept unknown JSON fields and would silently drop history.
/// Check on every native turn, including after a runtime downgrade/reconnect.
pub(super) async fn require_context_support(
    gateway_url: &str,
    context: Option<&TurnContext>,
    worker_inference: bool,
) -> Result<TurnSupport> {
    let client = super::build_http_client(gateway_url)?;
    check_gateway(&client, gateway_url, context, worker_inference).await
}

pub(super) async fn check_gateway(
    client: &reqwest::Client,
    gateway_url: &str,
    context: Option<&TurnContext>,
    worker_inference: bool,
) -> Result<TurnSupport> {
    let url = format!("{}/health", gateway_url.trim_end_matches('/'));
    let response = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await?
        .error_for_status()?;
    let direct = response.status() == reqwest::StatusCode::OK && response.url().as_str() == url;
    ensure!(
        direct || context.is_none_or(|c| c.tool_scope.is_none()),
        "Could not verify serverless tool restrictions on this gateway. No inference request was sent."
    );
    let health: serde_json::Value = response.json().await?;
    let mut support = check_context_support(&health, context, worker_inference)?;
    support.sandbox &= direct;
    support.continuity &= direct;
    Ok(support)
}

pub(super) fn has_video(c: &TurnContext) -> bool {
    c.current_message.iter().chain(&c.history).any(|message| {
        message["content"]
            .as_array()
            .is_some_and(|parts| parts.iter().any(|part| part["type"] == "video"))
    })
}

fn check_context_support(
    health: &serde_json::Value,
    context: Option<&TurnContext>,
    worker_inference: bool,
) -> Result<TurnSupport> {
    let mut required = vec![
        jcode_serverless::gateway::CAP_TURN_CONTEXT_V1,
        jcode_serverless::gateway::CAP_TURN_CANCEL_V1,
    ];
    if worker_inference {
        required.push(jcode_serverless::gateway::CAP_WORKER_INFERENCE_V1);
    }
    if context.is_some_and(|c| c.tool_scope.is_some()) {
        required.push(jcode_serverless::gateway::CAP_TOOL_SCOPE_V1);
    }
    if context.is_some_and(|c| c.jarvis.is_some()) {
        required.push(jcode_serverless::gateway::CAP_JARVIS_V1);
    }
    if context.is_some_and(|c| c.worker_handles_tools && !c.worker_owns_loop) {
        required.push(jcode_serverless::gateway::CAP_WORKER_CALLBACKS_V1);
    }
    if context.is_some_and(|c| c.route.is_some()) {
        required.push(jcode_serverless::gateway::CAP_EXACT_ROUTE_V1);
    }
    if context.is_some_and(|c| c.allow_account_failover || c.reasoning_effort.is_some()) {
        required.push(jcode_serverless::gateway::CAP_TURN_CONTROLS_V1);
    }
    if context.is_some_and(has_video) {
        required.push(jcode_serverless::gateway::CAP_VIDEO_INPUT_V1);
    }
    let capabilities = health["capabilities"].as_array();
    let offers = |name: &str| {
        capabilities.is_some_and(|caps| caps.iter().any(|cap| cap.as_str() == Some(name)))
    };
    for required in required {
        ensure!(
            offers(required),
            "Serverless gateway does not support required capability ({required}). Upgrade the runtime before retrying. No inference request was sent."
        );
    }
    let streaming = offers(jcode_serverless::gateway::CAP_TURN_STREAM_V1);
    Ok(TurnSupport {
        continuity: !worker_inference
            && offers(jcode_serverless::gateway::CAP_NATIVE_CONTINUITY_V1),
        progress: if streaming {
            ProgressMode::Stream
        } else {
            ProgressMode::LegacyPoll
        },
        // Optional only. A downgrade must still be able to run ordinary chat.
        sandbox: streaming
            && !worker_inference
            && capabilities.is_some_and(|caps| caps.iter().all(serde_json::Value::is_string))
            && offers(jcode_serverless::gateway::CAP_ENV_SANDBOX_V1),
    })
}

pub fn prepare_turn(messages: &[Message], system: &str) -> Result<(String, TurnContext)> {
    let (current, history) = messages
        .split_last()
        .ok_or_else(|| anyhow::anyhow!("serverless turn requires a user message"))?;
    ensure!(
        current.role == Role::User,
        "serverless turn must end with a user message"
    );
    // `prompt` remains useful for legacy transcript readers. The executor uses
    // current_message as the authoritative input, including non-text blocks.
    let prompt = current
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok((
        prompt,
        TurnContext {
            tool_scope: None,
            jarvis: None,
            worker_owns_loop: false,
            worker_handles_tools: false,
            inference_binding: None,
            feedback_enabled: false,
            supports_inline_html: false,
            submitting_client_env: None,
            route: None,
            account_quota: Default::default(),
            allow_account_failover: false,
            allow_model_fallback: None,
            retry_recoverable_rate_limits: false,
            reasoning_effort: None,
            history: history
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<_, _>>()?,
            // Native-agent relay calls use an empty string for "no override".
            // Never accidentally erase the gateway's default system prompt.
            system: (!system.is_empty()).then(|| system.to_string()),
            current_message: Some(serde_json::to_value(current)?),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_scope_only_subtracts_sdk_and_local_limits() -> Result<()> {
        use crate::tool::{
            hosted_tool_scope, install_creation_ceiling, register_session_tool_policy, sdk,
        };
        use jcode_serverless::gateway::{JarvisMode, ToolScope};
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let session = "tool-scope-overlays";
        let mut overlay = crate::protocol::SessionToolConfig::default();
        crate::jarvis_voice::add_speech(&mut overlay, JarvisMode::SpokenReplies);
        let mut config = crate::config::ToolConfig::default();
        assert_eq!(hosted_tool_scope(session, &config, Some(&overlay))?, None);
        config.codemode = false;
        assert_eq!(
            hosted_tool_scope(session, &config, None)?,
            Some(ToolScope::Except(vec!["codemode".into()]))
        );
        config.disable_base_tools = true;
        assert_eq!(
            hosted_tool_scope(session, &config, None)?,
            Some(ToolScope::Only(vec![]))
        );

        let names = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let _policy = register_session_tool_policy(
            session,
            Some(
                names("read edit write bash agentgrep")
                    .into_iter()
                    .collect(),
            ),
            ["write".to_owned()].into(),
        );
        install_creation_ceiling(session, Some(&names("read edit write agentgrep env")));
        overlay.enabled = Some(names("read edit write bash env"));
        overlay.disabled = names("edit");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        sdk::configure(session, "owner", overlay, tx)?;
        let (_, mut context) = prepare_turn(&[Message::user("test")], "")?;
        apply_tool_scope(&mut context, session, None)?;
        assert_eq!(
            context.tool_scope,
            Some(ToolScope::Only(vec!["read".into()]))
        );
        assert!(context.jarvis.is_none());
        Ok(())
    }

    #[test]
    fn tool_scope_needs_exact_capability_and_a_jcode_tool_loop() {
        use crate::tool::register_session_tool_policy;
        use jcode_serverless::gateway::{CAP_TOOL_SCOPE_V1, ToolScope};
        use serde_json::json;

        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let session = "tool-scope-worker";
        let (_, mut context) = prepare_turn(&[Message::user("test")], "").unwrap();
        let mut health = json!({"capabilities":["turn_context.v1", "turns.cancel.v1", "worker_inference.v1", "worker_callbacks.v1", null]});
        let _unrestricted = register_session_tool_policy(session, None, Default::default());
        context.worker_owns_loop = true;
        apply_tool_scope(&mut context, session, None).unwrap();
        assert!(context.tool_scope.is_none());
        check_context_support(&health, Some(&context), true).unwrap();

        let _empty =
            register_session_tool_policy(session, Some(Default::default()), Default::default());
        let error = apply_tool_scope(&mut context, session, None).unwrap_err();
        assert!(error.to_string().contains("No inference request was sent"));
        context.worker_owns_loop = false;
        context.worker_handles_tools = true;
        let error = apply_tool_scope(&mut context, session, None).unwrap_err();
        assert!(error.to_string().contains("No inference request was sent"));
        context.worker_handles_tools = false;
        apply_tool_scope(&mut context, session, None).unwrap();
        assert_eq!(context.tool_scope, Some(ToolScope::Only(vec![])));
        for invalid in [
            json!(null),
            json!("tool_scope.v10"),
            json!("TOOL_SCOPE.V1"),
            json!([CAP_TOOL_SCOPE_V1]),
        ] {
            health["capabilities"][4] = invalid;
            let error = check_context_support(&health, Some(&context), true).unwrap_err();
            assert!(error.to_string().contains(CAP_TOOL_SCOPE_V1));
        }
        health["capabilities"][4] = json!(CAP_TOOL_SCOPE_V1);
        context.worker_handles_tools = true;
        check_context_support(&health, Some(&context), true).unwrap();
    }

    #[test]
    fn sandbox_is_optional_and_requires_an_exact_streaming_gateway_capability() {
        use serde_json::json;
        let mut health =
            json!({"capabilities":["turn_context.v1", "turns.cancel.v1", "turns.stream.v1"]});
        let ordinary = check_context_support(&health, None, false).unwrap();
        assert_eq!(ordinary.progress, ProgressMode::Stream);
        assert!(!ordinary.sandbox);
        health["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!(null));
        for cap in [
            json!("env.sandbox.v10"),
            json!("ENV.SANDBOX.V1"),
            json!(["env.sandbox.v1"]),
            json!(null),
        ] {
            health["capabilities"][3] = cap;
            assert!(!check_context_support(&health, None, false).unwrap().sandbox);
        }
        health["capabilities"][3] = json!("env.sandbox.v1");
        assert!(check_context_support(&health, None, false).unwrap().sandbox);
        health["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!("worker_inference.v1"));
        assert!(!check_context_support(&health, None, true).unwrap().sandbox);
        health["capabilities"][2] = json!("turns.progress.v1");
        let legacy = check_context_support(&health, None, false).unwrap();
        assert_eq!(legacy.progress, ProgressMode::LegacyPoll);
        assert!(!legacy.sandbox);
    }

    #[test]
    fn structured_roles_tools_and_attachments_are_not_flattened() {
        let raw = serde_json::json!([
            {"role":"user", "content":[{"type":"text", "text":"first"}]},
            {"role":"assistant", "content":[{"type":"tool_use", "id":"call", "name":"read", "input":{"path":"image.png"}, "thought_signature":"signed"}]},
            {"role":"user", "content":[{"type":"tool_result", "tool_use_id":"call", "content":"original output"}, {"type":"image", "media_type":"image/png", "data":"history-image"}]},
            {"role":"assistant", "content":[{"type":"text", "text":"first answer"}]},
            {"role":"user", "content":[{"type":"text", "text":"second"}, {"type":"image", "media_type":"image/png", "data":"current-image"}]}
        ]);
        let messages: Vec<Message> = serde_json::from_value(raw).unwrap();
        let (prompt, context) = prepare_turn(&messages, "system override").unwrap();
        assert_eq!(prompt, "second");
        assert_eq!(context.system.as_deref(), Some("system override"));
        assert_eq!(context.history.len(), 4);
        for (actual, expected) in context.history.iter().zip(&messages[..4]) {
            assert_eq!(*actual, serde_json::to_value(expected).unwrap());
        }
        assert_eq!(
            context.current_message.unwrap(),
            serde_json::to_value(&messages[4]).unwrap()
        );
    }

    #[test]
    fn jarvis_requires_a_capable_gateway_only_for_voice_turns() {
        use jcode_serverless::gateway::{
            CAP_JARVIS_V1, CAP_TURN_CANCEL_V1, CAP_TURN_CONTEXT_V1, JarvisMode,
        };
        let health = serde_json::json!({"capabilities":[CAP_TURN_CONTEXT_V1, CAP_TURN_CANCEL_V1]});
        let (_, mut context) = prepare_turn(&[Message::user("hello")], "").unwrap();
        assert!(
            serde_json::to_value(&context)
                .unwrap()
                .get("jarvis")
                .is_none()
        );
        check_context_support(&health, Some(&context), false).unwrap();
        context.jarvis = Some(JarvisMode::SpokenReplies);
        assert!(
            check_context_support(&health, Some(&context), false)
                .unwrap_err()
                .to_string()
                .contains(CAP_JARVIS_V1)
        );
    }

    #[test]
    fn video_requires_capability_for_current_and_historical_clips_only() {
        use jcode_serverless::gateway::{
            CAP_TURN_CANCEL_V1, CAP_TURN_CONTEXT_V1, CAP_VIDEO_INPUT_V1,
        };
        let health = serde_json::json!({"capabilities":[CAP_TURN_CONTEXT_V1, CAP_TURN_CANCEL_V1]});
        let msg = Message::user_with_images("watch", vec![("video/mp4".into(), "clip".into())]);
        let (_, mut context) = prepare_turn(&[msg], "").unwrap();
        assert!(
            check_context_support(&health, Some(&context), false)
                .unwrap_err()
                .to_string()
                .contains(CAP_VIDEO_INPUT_V1)
        );
        context
            .history
            .push(context.current_message.take().unwrap());
        context.current_message = Some(serde_json::to_value(Message::user("next")).unwrap());
        assert!(check_context_support(&health, Some(&context), false).is_err());
        let upgraded = serde_json::json!({"capabilities":[CAP_TURN_CONTEXT_V1, CAP_TURN_CANCEL_V1, CAP_VIDEO_INPUT_V1]});
        check_context_support(&upgraded, Some(&context), false).unwrap();
        context.history.clear();
        check_context_support(&health, Some(&context), false).unwrap();
    }

    #[test]
    fn image_only_input_is_preserved() {
        let messages: Vec<Message> = serde_json::from_value(serde_json::json!([
            {"role":"user", "content":[{"type":"image", "media_type":"image/png", "data":"image"}]}
        ]))
        .unwrap();
        let (prompt, context) = prepare_turn(&messages, "").unwrap();
        assert!(prompt.is_empty());
        assert!(context.history.is_empty());
        assert!(context.system.is_none());
        assert_eq!(
            context.current_message.unwrap()["content"][0]["data"],
            "image"
        );
    }

    #[tokio::test]
    async fn provider_complete_forwards_native_context() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let _policy =
            crate::tool::register_session_tool_policy("native-session", None, Default::default());
        for (automatic, enabled, renderer, permitted) in [
            (false, true, false, true),
            (true, true, true, true),
            (true, false, true, false),
        ] {
            let _setting = jcode_env::EnvVarGuard::set(
                "JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER",
                enabled.to_string(),
            );
            crate::tool::inline_html::ISSUER
                .scope(
                    renderer.then(|| "native-session".to_owned()),
                    check_native_context(automatic, enabled, renderer, permitted),
                )
                .await;
        }
    }

    async fn check_native_context(automatic: bool, enabled: bool, renderer: bool, permitted: bool) {
        use crate::provider::Provider;
        use futures::StreamExt;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpStream;

        async fn headers(stream: &mut BufReader<TcpStream>) -> String {
            let mut result = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    return result;
                }
                result.push_str(&line);
            }
        }

        let messages: Vec<Message> = serde_json::from_value(serde_json::json!([
            {"role":"user", "content":[{"type":"text", "text":"original first prompt"}]},
            {"role":"assistant", "content":[{"type":"tool_use", "id":"call", "name":"read", "input":{"file_path":"a.png"}}]},
            {"role":"user", "content":[{"type":"tool_result", "tool_use_id":"call", "content":"exact tool output"}, {"type":"image", "media_type":"image/png", "data":"historical-image"}]},
            {"role":"assistant", "content":[{"type":"text", "text":"first answer"}]},
            {"role":"user", "content":[{"type":"text", "text":"second prompt"}, {"type":"image", "media_type":"image/png", "data":"current-image"}]}
        ])).unwrap();
        let mut expected_context = prepare_turn(&messages, "native system").unwrap().1;
        expected_context.allow_account_failover = automatic && enabled;
        expected_context.feedback_enabled = crate::telemetry::is_enabled();
        expected_context.supports_inline_html = renderer && permitted;
        expected_context.retry_recoverable_rate_limits = crate::config::config()
            .provider
            .anthropic_retry_recoverable_rate_limits;
        expected_context.reasoning_effort = Some("high".into());
        expected_context.route = Some(jcode_serverless::gateway::TurnRoute {
            model: "claude-opus-5-5".into(),
            api_method: Some("claude-oauth@claude-otter".into()),
        });
        let mut expected = serde_json::to_value(expected_context).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut worker = BufReader::new(stream);
            let head = headers(&mut worker).await;
            assert!(head.starts_with("POST /v1/sessions/native-session/worker "));
            let id = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case(jcode_serverless::gateway::CLIENT_ENV_HEADER))
                .unwrap()
                .1
                .trim();
            expected["submitting_client_env"] =
                uuid::Uuid::parse_str(id).unwrap().to_string().into();
            worker.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await.unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut health = BufReader::new(stream);
            assert!(headers(&mut health).await.starts_with("GET /health "));
            let body = r#"{"capabilities":["turns.v1","turn_context.v1","turn_controls.v1","turns.cancel.v1","exact_route.v1"]}"#;
            health.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut turn = BufReader::new(stream);
            let head = headers(&mut turn).await;
            assert!(head.starts_with("POST /v1/sessions/native-session/turn "));
            let length = head
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            let mut body = vec![0; length];
            turn.read_exact(&mut body).await.unwrap();
            let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["prompt"], "second prompt");
            assert_eq!(request["context"], expected);
            let body =
                r#"{"response":"native response","served_model":"claude-opus-5-5-20990101"}"#;
            turn.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            let mut line = String::new();
            assert_eq!(worker.read_line(&mut line).await.unwrap(), 0);
        });
        let provider = super::super::ServerlessGatewayProvider {
            inference: None,
            gateway_url: gateway,
            grant: "grant".into(),
            grant_lifecycle: None,
            selection: std::sync::Mutex::new(super::super::exact_route::Selection::new(
                "anthropic".into(),
            )),
            serving: Default::default(),
            interrupts: Default::default(),
            execution: super::super::exec_worker::ExecutionWorker::new(
                std::env::current_dir().unwrap(),
            ),
        };
        crate::provider::restore_session_model(
            &provider,
            "claude-opus-5-5",
            Some("serverless"),
            Some("claude-oauth@claude-otter"),
            automatic,
        )
        .unwrap();
        assert_eq!(provider.automatic_account_failover(), automatic);
        provider.set_session_id("native-session");
        provider.set_reasoning_effort("high").unwrap();
        use crate::tool::Tool;
        let tools: Vec<_> = permitted
            .then(|| crate::tool::inline_html::InlineHtml.to_definition())
            .into_iter()
            .collect();
        let mut stream = provider
            .complete(&messages, &tools, "native system", None)
            .await
            .unwrap();
        assert!(matches!(stream.next().await.unwrap().unwrap(),
            crate::message::StreamEvent::ResolvedModel { model } if model == "claude-opus-5-5-20990101"));
        assert_eq!(provider.model(), "claude-opus-5-5");
        assert_eq!(
            provider.serving_model().as_deref(),
            Some("claude-opus-5-5-20990101")
        );
        assert!(
            matches!(stream.next().await.unwrap().unwrap(), crate::message::StreamEvent::TextDelta(text) if text == "native response")
        );
        drop(stream);
        drop(provider);
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn native_turn_refuses_gateway_without_context_capability_before_inference() {
        let _runtime = crate::serverless_client::test_runtime();
        assert_missing_capability(false, false, false).await;
    }

    #[tokio::test]
    async fn saved_account_refuses_gateway_without_exact_route_capability_before_inference() {
        let _runtime = crate::serverless_client::test_runtime();
        assert_missing_capability(true, false, false).await;
    }

    #[tokio::test]
    async fn requested_effort_refuses_gateway_without_turn_controls_before_inference() {
        let _runtime = crate::serverless_client::test_runtime();
        assert_missing_capability(false, true, false).await;
    }

    #[tokio::test]
    async fn sdk_turn_requires_native_callback_support_before_inference() {
        assert_missing_capability(false, false, true).await;
    }

    async fn assert_missing_capability(exact_route: bool, turn_controls: bool, sdk: bool) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /health "));
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let body = if sdk {
                r#"{"capabilities":["turns.v1","turn_context.v1","turns.cancel.v1","worker_inference.v1"]}"#
            } else if exact_route || turn_controls {
                r#"{"capabilities":["turns.v1","turn_context.v1","turns.cancel.v1"]}"#
            } else {
                r#"{"capabilities":["turns.v1"]}"#
            };
            stream.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept())
                    .await
                    .is_err(),
                "native turn reached an old gateway"
            );
        });
        let context = TurnContext {
            tool_scope: None,
            jarvis: None,
            worker_owns_loop: false,
            worker_handles_tools: sdk,
            inference_binding: None,
            feedback_enabled: false,
            supports_inline_html: false,
            submitting_client_env: None,
            account_quota: Default::default(),
            allow_account_failover: false,
            allow_model_fallback: None,
            retry_recoverable_rate_limits: false,
            reasoning_effort: turn_controls.then(|| "high".into()),
            route: exact_route.then(|| jcode_serverless::gateway::TurnRoute {
                model: "claude-opus-5-5".into(),
                api_method: Some("claude-oauth@claude-otter".into()),
            }),
            history: Vec::new(),
            system: None,
            current_message: None,
        };
        let error = if sdk {
            // Only a native provider can own an SDK worker. The public raw
            // turn helper correctly rejects it before doing any HTTP at all.
            super::require_context_support(&gateway, Some(&context), true)
                .await
                .unwrap_err()
        } else {
            super::super::send_turn_with_context(
                &gateway,
                "native-session",
                "grant",
                "anthropic",
                "prompt",
                Some(context),
            )
            .await
            .unwrap_err()
        };
        assert!(error.to_string().contains(if sdk {
            "worker_callbacks.v1"
        } else if turn_controls {
            "turn_controls.v1"
        } else if exact_route {
            "exact_route.v1"
        } else {
            "turn_context.v1"
        }));
        assert!(error.to_string().contains("No inference request was sent"));
        server.await.unwrap();
    }
}
