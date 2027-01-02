//! Tenant-scoped native conversation restoration for gateway turns.

use crate::agent::Agent;
use crate::message::{ContentBlock, Message, Role};
use crate::session::{Session, StoredMessage};
use anyhow::{Context, Result, ensure};
use jcode_serverless::TenantContext;
use jcode_serverless::gateway::{TurnContext, TurnRequest, TurnResult};
use std::collections::BTreeMap;

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Conversation {
    #[serde(default)]
    messages: Vec<Message>,
    #[serde(default)]
    system: Option<String>,
    #[serde(default)]
    relay_history: Option<Vec<Message>>,
}

fn read_optional(ctx: &TenantContext, path: &str) -> Result<Option<Vec<u8>>> {
    match ctx.store().read_scoped(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).context("read tenant conversation"),
    }
}

fn text_message(role: Role, text: String) -> Message {
    Message {
        role,
        content: vec![ContentBlock::Text {
            text,
            cache_control: None,
        }]
        .into(),
        timestamp: None,
        tool_duration_ms: None,
    }
}

fn load_history(ctx: &TenantContext, session_id: &str) -> Result<Conversation> {
    // Older prompt-only clients still get previous turns. Never consult the
    // process-global Session directory to discover another tenant's history.
    #[derive(serde::Deserialize)]
    struct Transcript {
        turns: Vec<Turn>,
        #[serde(default)]
        context: Option<TurnContext>,
        #[serde(default)]
        relay_history: Option<Vec<Message>>,
    }
    #[derive(serde::Deserialize)]
    struct Turn {
        prompt: String,
        response: String,
    }
    let mut conversation = Conversation::default();
    if let Some(bytes) = read_optional(ctx, &format!("sessions/{session_id}.json"))? {
        let transcript: Transcript =
            serde_json::from_slice(&bytes).context("decode legacy tenant transcript")?;
        if let Some(context) = transcript.context {
            return Ok(Conversation {
                messages: context
                    .history
                    .into_iter()
                    .map(serde_json::from_value)
                    .collect::<std::result::Result<_, _>>()
                    .context("decode saved native conversation")?,
                system: context.system,
                relay_history: transcript.relay_history,
            });
        }
        for turn in transcript.turns {
            conversation
                .messages
                .push(text_message(Role::User, turn.prompt));
            conversation
                .messages
                .push(text_message(Role::Assistant, turn.response));
        }
    }
    Ok(conversation)
}

// Local timestamps and tool durations can differ between the relay and gateway.
fn same_message(a: &Message, b: &Message) -> Result<bool> {
    Ok(a.role == b.role && serde_json::to_value(&a.content)? == serde_json::to_value(&b.content)?)
}

fn starts_with(messages: &[Message], prefix: &[Message]) -> Result<bool> {
    if messages.len() < prefix.len() {
        return Ok(false);
    }
    for (message, prior) in messages.iter().zip(prefix) {
        if !same_message(message, prior)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// take_relayed_round can split a native assistant message containing several
// calls into one assistant/user pair per receipt. Only the first gets the text.
fn split_receipts_len(reply: &[Message], rounds: &[Message]) -> Result<Option<usize>> {
    let mut native = rounds.iter();
    // An odd trailing message is not a receipt pair and stays in the new input.
    let (pairs, _) = reply.as_chunks::<2>();
    let mut echoed = pairs.iter();
    let mut consumed = 0;
    while let Some(assistant) = native.next() {
        let blocks = assistant.content.as_slice();
        let first = usize::from(matches!(blocks.first(), Some(ContentBlock::Text { .. })));
        if assistant.role != Role::Assistant || first == blocks.len() {
            return Ok(None);
        }
        for (index, block) in blocks[first..].iter().enumerate() {
            let (ContentBlock::ToolUse { id, .. }, Some(result), Some([call, receipt])) =
                (block, native.next(), echoed.next())
            else {
                return Ok(None);
            };
            let expected = if index == 0 {
                &blocks[..=first]
            } else {
                std::slice::from_ref(block)
            };
            if call.role != Role::Assistant
                || serde_json::to_value(&call.content)? != serde_json::to_value(expected)?
                || result.role != Role::User
                || !matches!(result.content.as_slice(), [ContentBlock::ToolResult { tool_use_id, .. }] if tool_use_id == id)
                || !same_message(receipt, result)?
            {
                return Ok(None);
            }
            consumed += 2;
        }
    }
    Ok(Some(consumed))
}

/// Number of submitted messages already represented by the native checkpoint.
fn relay_prefix_len(
    submitted: &[Message],
    baseline: &[Message],
    native: &[Message],
) -> Result<Option<usize>> {
    let Some((answer, input)) = baseline.split_last() else {
        return Ok(None);
    };
    // Always verify the entire prior request, including the part that the
    // gateway summarized. A matching prompt alone is not continuity evidence.
    if submitted.len() < baseline.len() || !starts_with(submitted, input)? {
        return Ok(None);
    }
    let reply = &submitted[input.len()..];
    if same_message(answer, &reply[0])? {
        return Ok(Some(baseline.len())); // Text-only relay.
    }

    // Streaming relays also record the tool rounds before the final text.
    // Anchor those rounds to the native turn, not an arbitrary occurrence of
    // the answer. Missing, edited or truncated receipts must not restore it.
    let Some(prompt) = input.last() else {
        return Ok(None);
    };
    if reply[0].role != Role::Assistant
        || !reply[0]
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
    {
        return Ok(None);
    }
    let Some(start) = native.iter().rposition(|m| {
        m.role == Role::User
            && !m
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
    }) else {
        return Ok(None);
    };
    let [native_prompt, rounds @ .., native_answer] = &native[start..] else {
        return Ok(None);
    };
    if rounds.last().is_none_or(|m| m.role != Role::User)
        || answer.role != Role::Assistant
        || !same_message(prompt, native_prompt)?
        || !same_message(answer, native_answer)?
    {
        return Ok(None);
    }
    let echoed = if starts_with(reply, rounds)? {
        rounds.len()
    } else if let Some(count) = split_receipts_len(reply, rounds)? {
        count
    } else {
        return Ok(None);
    };
    let Some(final_message) = reply.get(echoed) else {
        return Ok(None);
    };
    Ok(same_message(answer, final_message)?.then_some(baseline.len() + echoed))
}

pub(super) fn restore(
    ctx: &TenantContext,
    session_id: &str,
    req: &TurnRequest,
    session: &mut Session,
) -> Result<()> {
    let (history, current) = if let Some(context) = &req.context {
        let mut messages = context
            .history
            .iter()
            .cloned()
            .map(serde_json::from_value)
            .collect::<std::result::Result<Vec<Message>, _>>()
            .context("decode native conversation history")?;
        // Direct phone history is already the exact durable native history.
        if !messages.is_empty() && ctx.mobile_workspace(session_id).is_none() {
            let durable = load_history(ctx, session_id)?;
            if let Some(baseline) = &durable.relay_history
                && let Some(consumed) = relay_prefix_len(&messages, baseline, &durable.messages)?
            {
                let suffix = messages.split_off(consumed);
                messages = durable.messages;
                messages.extend(suffix);
            }
        }
        let current: Message = match &context.current_message {
            Some(value) => {
                serde_json::from_value(value.clone()).context("decode native current message")?
            }
            None => text_message(Role::User, req.prompt.clone()),
        };
        (
            Conversation {
                messages,
                system: context.system.clone(),
                relay_history: None,
            },
            current,
        )
    } else {
        (
            load_history(ctx, session_id)?,
            text_message(Role::User, req.prompt.clone()),
        )
    };
    ensure!(
        current.role == Role::User,
        "current gateway message must have user role"
    );
    session.system_prompt = history.system;
    session.replace_messages(
        history
            .messages
            .into_iter()
            .chain(std::iter::once(current))
            .enumerate()
            .map(|(index, message)| StoredMessage {
                id: format!("gateway-{}-{index}", session.id),
                role: message.role,
                content: message.content,
                timestamp: message.timestamp,
                tool_duration_ms: message.tool_duration_ms,
                display_role: None,
                token_usage: None,
            })
            .collect(),
    );
    Ok(())
}

/// Map an agent client event to a live display event for the relay client.
fn live_event(
    event: crate::protocol::ServerEvent,
) -> Option<jcode_serverless::gateway::LiveTurnEvent> {
    use crate::protocol::ServerEvent as E;
    use jcode_serverless::gateway::LiveTurnEvent as L;
    Some(match event {
        E::RetryRollback { attempt, max } => L::RetryRollback { attempt, max },
        E::TextDelta { text } if !text.is_empty() => L::Text { text },
        E::ReasoningDelta { text } if !text.is_empty() => L::Reasoning { text },
        E::ReasoningDone { duration_secs } => L::ReasoningDone { duration_secs },
        E::ToolStart { id, name } => L::ToolStart { id, name },
        E::ToolInput { id, delta } => L::ToolInput { id, delta },
        E::ToolExec { id, .. } => L::ToolExec { id },
        E::ToolDone {
            id, output, error, ..
        } => L::ToolDone {
            id,
            is_error: error.is_some(),
            output: match error {
                Some(error) if output.is_empty() => error,
                _ => output,
            },
        },
        E::SoftInterruptInjected {
            content,
            display_role,
            client_ids,
            ..
        } => L::Interleaved {
            content,
            // On this local event None denotes ordinary human input. On the
            // gateway wire it means an old sender with unknown provenance.
            display_role: Some(display_role.unwrap_or_else(|| "user".into())),
            client_ids,
        },
        _ => return None,
    })
}

pub(super) async fn execute(
    agent: &mut Agent,
    endpoint: Option<std::sync::Arc<super::swarm::Endpoint>>,
) -> Result<TurnResult> {
    // Run the turn already assembled above. The ordinary capture API appends a
    // text-only user message and would duplicate/drop the native current input.
    let prior_message_ids: std::collections::HashSet<_> = agent
        .session_for_history()
        .messages
        .iter()
        .map(|message| message.id.clone())
        .collect();
    let lease = agent.claim_server_turn()?;
    if let Some(root) = endpoint.clone() {
        lease
            .swarm_nudge
            .watch(move || root.active_workers_for_root());
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    // Relay display events (text, reasoning, tools) to the live progress so the
    // submitting client renders the remote loop like a local turn.
    let report = jcode_serverless::gateway::live_event_reporter();
    let preview = jcode_serverless::gateway::live_video_preview_reporter();
    let report_workers = jcode_serverless::gateway::live_worker_reporter();
    let report_execution = jcode_serverless::gateway::live_execution_reporter();
    let session_id = agent.session_id().to_owned();
    let mut changes = crate::bus::Bus::global().subscribe();
    let coordinator = endpoint.clone();
    let mut drain = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
        let (Some(report), Some(report_workers)) = (report, report_workers) else {
            while rx.recv().await.is_some() {}
            return;
        };
        // Worker lane mirrors also publish here, even without a parent tool call.
        let mut last = None;
        let sample_workers = || {
            let workers = endpoint
                .as_ref()
                .map_or_else(BTreeMap::new, |e| e.live_statuses());
            let active = !workers.is_empty();
            report_workers(workers);
            active
        };
        let mut refresh = || {
            if let Some(event) = crate::serverless_todos::snapshot_with_workers(
                &session_id,
                &mut last,
                endpoint
                    .as_ref()
                    .map_or_else(BTreeMap::new, |e| e.statuses()),
            ) {
                report(event);
            }
            sample_workers()
        };
        // The submitting device is not necessarily the selected executor.
        // Follow env switches/reconnections, including during long tools.
        let sample_execution = || async {
            super::remote_exec::refresh_activity(&session_id);
            if let Some(report) = &report_execution {
                report(
                    super::remote_exec::selected_worker_usage(&session_id, None)
                        .await
                        .0,
                );
            }
        };
        sample_execution().await;
        let mut active = refresh();
        // Worker counters replace the previous sample. Only card and tool
        // changes append a Todos event, as required by older clients.
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.reset();
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if active { active = sample_workers(); }
                    sample_execution().await;
                }
                event = rx.recv() => {
                    let Some(event) = event else { break };
                    if let crate::protocol::ServerEvent::StatusDetail { detail } = &event
                        && let Some(preview) = &preview
                    {
                        match detail.as_str() {
                            crate::message::video::PREVIEW => preview(false),
                            crate::message::video::PREVIEW_OMITTED => preview(true),
                            _ => {}
                        }
                    }
                    if let Some(event) = live_event(event) { report(event); }
                }
                change = changes.recv() => match change {
                    Ok(crate::bus::BusEvent::TodoStateStored(id)) if id == session_id => active = refresh(),
                    Ok(crate::bus::BusEvent::ToolUpdated(event))
                        if endpoint.as_ref().is_some_and(|e| e.tool_activity(&event)) => active = refresh(),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(e) = &endpoint { e.clear_activity(); }
                        active = refresh();
                    }
                    _ => {}
                }
            }
        }
        refresh();
        sample_execution().await;
    }));
    // Move interleaves the client posts mid-turn into the agent's soft
    // interrupt queue so they land at the next safe point, as in a local turn.
    // A cancelled gateway future drops its join handles without stopping
    // their tasks. Keep the pump scoped to the turn instead of detaching it.
    let mut pumps = tokio::task::JoinSet::new();
    if let Some(mut inbox) = jcode_serverless::gateway::live_interleave_receiver() {
        let queue = agent.soft_interrupt_queue();
        let session_id = agent.session_id().to_owned();
        pumps.spawn(async move {
            loop {
                inbox
                    .deliver(|batch| enqueue_interleaves(&session_id, &queue, batch))
                    .await;
            }
        });
    }
    // Keep the full agent and its tool receipt waiters out of the nested
    // task-local futures. In debug builds their moves can exhaust the stack.
    let work = Box::pin(agent.continue_turn_after_failover(&lease, None, tx));
    let result = match &coordinator {
        Some(root) => root.with_todo_events(work).await,
        None => work.await,
    };
    // The gateway may stop polling us at either cleanup await below.
    if let Err(error) = &result
        && let Some(report) = jcode_serverless::gateway::LiveTurnProgress::failure_reporter()
    {
        report(error);
    }
    if !pumps.is_empty() {
        pumps.shutdown().await;
        // Interleaves that arrived after the last safe point were not
        // injected. The client restores and resends those as its next turn,
        // so drop them here rather than replay them twice.
        agent
            .soft_interrupt_queue()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|m| {
                !matches!(
                    m.source,
                    jcode_agent_runtime::SoftInterruptSource::User
                        | jcode_agent_runtime::SoftInterruptSource::JarvisUser
                )
            });
    }
    // Deliver queued events. The sender drops with the turn; the timeout only
    // guards against a stray clone keeping the channel open.
    if tokio::time::timeout(std::time::Duration::from_secs(1), &mut drain)
        .await
        .is_err()
    {
        drain.abort();
    }
    result?;
    // A fresh agent restores this context next turn. Don't resurrect the
    // entire transcript that just triggered compaction.
    let messages = agent.gateway_continuation_history().await;
    let session = agent.session_for_history();
    let response = session
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant && !prior_message_ids.contains(&message.id))
        .map_or_else(String::new, |message| {
            crate::message::provider_native::visible_text_parts(&message.content).join("\n")
        });
    Ok(TurnResult {
        usage: None,
        served_account: None,
        response,
        context: Some(TurnContext {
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
            reasoning_effort: session.reasoning_effort.clone(),
            history: messages
                .iter()
                .map(serde_json::to_value)
                .collect::<std::result::Result<_, _>>()?,
            system: session.system_prompt.clone(),
            current_message: None,
        }),
    })
}

fn enqueue_interleaves(
    session_id: &str,
    queue: &jcode_agent_runtime::SoftInterruptQueue,
    pending: Vec<jcode_serverless::gateway::InterleaveRequest>,
) {
    if pending.is_empty() {
        return;
    }
    let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
    for request in pending {
        queue.push(jcode_agent_runtime::SoftInterruptMessage {
            content: request.content,
            images: request.images,
            urgent: false,
            source: if request.display_role.as_deref() == Some("jarvis_user") {
                jcode_agent_runtime::SoftInterruptSource::JarvisUser
            } else {
                jcode_agent_runtime::SoftInterruptSource::User
            },
            client_id: request.client_id,
        });
    }
    drop(queue);
    crate::wait_registry::notify_user_input(session_id);
}

#[cfg(test)]
#[path = "conversation/checkpoint_tests.rs"]
mod checkpoint_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{StreamEvent, ToolDefinition};
    use crate::provider::{EventStream, Provider};
    use jcode_serverless::auth_proxy::{GRANT_HEADER, TenantGrantSigner};
    use jcode_serverless::{SecretString, TenantId};
    use std::sync::{Arc, Mutex};

    #[test]
    fn interleave_live_event_marks_human_input_and_keeps_notice_roles() {
        for role in [
            None,
            Some("system"),
            Some("background_task"),
            Some("file_activity"),
            Some("jarvis_user"),
        ] {
            let live = live_event(crate::protocol::ServerEvent::SoftInterruptInjected {
                content: "same".into(),
                display_role: role.map(str::to_owned),
                point: "D".into(),
                tools_skipped: None,
                client_ids: vec![],
            })
            .unwrap();
            let wire = serde_json::to_value(live).unwrap();
            assert_eq!(wire["display_role"], role.unwrap_or("user"));
        }
    }

    #[tokio::test]
    async fn gateway_asap_wakes_live_wait_after_queueing() {
        let session = "gateway-asap-wait";
        let queue = jcode_agent_runtime::SoftInterruptQueue::default();
        let wake = crate::wait_registry::user_input_arrived(session);
        tokio::pin!(wake);
        enqueue_interleaves(session, &queue, vec![]);
        assert!(futures::poll!(&mut wake).is_pending());
        enqueue_interleaves(
            session,
            &queue,
            serde_json::from_value(serde_json::json!([
                {"content": "change direction", "client_id": "asap-1"},
                {"content": "change direction", "display_role": "jarvis_user"}
            ]))
            .unwrap(),
        );
        assert!(futures::poll!(&mut wake).is_ready());
        let pending = queue.lock().unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(
            pending[0].source,
            jcode_agent_runtime::SoftInterruptSource::User
        );
        assert_eq!(pending[0].client_id.as_deref(), Some("asap-1"));
        assert_eq!(
            pending[1].source,
            jcode_agent_runtime::SoftInterruptSource::JarvisUser
        );
    }

    type RecordedRequests = Arc<Mutex<Vec<(Vec<Message>, String)>>>;

    #[derive(Clone, Default)]
    struct ObservingProvider {
        requests: RecordedRequests,
        tool_first: bool,
        html_first: bool,
        html_offers: Arc<Mutex<Vec<bool>>>,
        reject_first: Option<&'static str>,
    }

    #[async_trait::async_trait]
    impl Provider for ObservingProvider {
        async fn complete(
            &self,
            messages: &[Message],
            _tools: &[ToolDefinition],
            system: &str,
            _resume: Option<&str>,
        ) -> Result<EventStream> {
            let step = {
                let mut requests = self.requests.lock().unwrap();
                requests.push((messages.to_vec(), system.to_string()));
                requests.len()
            };
            if step == 1
                && let Some(error) = self.reject_first
            {
                anyhow::bail!(error);
            }
            self.html_offers
                .lock()
                .unwrap()
                .push(_tools.iter().any(|t| t.name == "inline_html"));
            if self.html_first && step == 1 {
                return Ok(Box::pin(futures::stream::iter(vec![
                    Ok(StreamEvent::ToolUseStart {
                        id: "card-1".into(),
                        name: "inline_html".into(),
                    }),
                    Ok(StreamEvent::ToolInputDelta(
                        serde_json::json!({"title":"XPS", "html":"<p>Two programs</p>"})
                            .to_string(),
                    )),
                    Ok(StreamEvent::ToolUseEnd),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".into()),
                    }),
                ])));
            }
            if self.tool_first && step == 1 {
                return Ok(Box::pin(futures::stream::iter(vec![
                    Ok(StreamEvent::ToolUseStart { id: "gateway-env-1".into(), name: "env".into() }),
                    Ok(StreamEvent::ToolInputDelta(serde_json::json!({"action":"list", "intent":"inspect connected execution environments"}).to_string())),
                    Ok(StreamEvent::ToolUseEnd),
                    Ok(StreamEvent::MessageEnd { stop_reason: Some("tool_use".into()) }),
                ])));
            }
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamEvent::TextDelta("native answer".into())),
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                }),
            ])))
        }
        fn supports_compaction(&self) -> bool {
            self.reject_first.is_some()
        }
        fn name(&self) -> &str {
            "mock-native-conversation"
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
    }

    struct RestoreHome(Option<std::ffi::OsString>);
    impl Drop for RestoreHome {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => crate::env::set_var("JCODE_HOME", value),
                None => crate::env::remove_var("JCODE_HOME"),
            }
            crate::config::Config::invalidate_cache();
        }
    }

    #[tokio::test]
    async fn gateway_inline_html_is_executed_only_for_the_submitting_turn() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let storage = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("preview-contract-test"));
        let grant = signer.issue(&TenantId::remote("preview-phone").unwrap(), "anthropic", 60);
        let observed = ObservingProvider {
            html_first: true,
            ..Default::default()
        };
        let provider = observed.clone();
        let gateway = crate::serverless_runtime::start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            storage.path().to_owned(),
            "http://127.0.0.1:1".into(),
            signer,
            Arc::new(move |_, _| Ok(Arc::new(provider.clone()))),
        )
        .await
        .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{}/v1/sessions/preview/turn", gateway.addr());
        let store = jcode_serverless::TenantStore::for_tenant(
            storage.path(),
            TenantId::remote("preview-phone").unwrap(),
        )
        .unwrap();
        let (prompt, mut context) = crate::serverless_client::conversation::prepare_turn(
            &[Message::user("show a diagram")],
            "",
        )
        .unwrap();
        context.supports_inline_html = true;
        for request in [
            serde_json::json!({"provider":"anthropic", "prompt":prompt, "context":context}),
            serde_json::json!({"provider":"anthropic", "prompt":"legacy follow-up"}),
        ] {
            let response = client
                .post(&url)
                .header(GRANT_HEADER, grant.expose())
                .json(&request)
                .send()
                .await
                .unwrap();
            let status = response.status();
            let body = response.text().await.unwrap();
            assert!(status.is_success(), "{status}: {body}");
            // The model sees a timing-decorated copy. UI clients replay the
            // exact tool receipts in the durable native transcript instead.
            let bytes = store.read_scoped("sessions/preview.json").unwrap();
            let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(saved["context"].get("supports_inline_html").is_none());
            let messages: Vec<Message> =
                serde_json::from_value(saved["context"]["history"].clone()).unwrap();
            assert!(messages.iter().flat_map(|m| &m.content).any(|b| matches!(b,
                ContentBlock::ToolUse { id, name, input, .. } if id == "card-1" && name == "inline_html" && input["html"] == "<p>Two programs</p>")));
            assert!(messages.iter().flat_map(|m| &m.content).any(|b| matches!(b,
                ContentBlock::ToolResult { tool_use_id, content, .. } if tool_use_id == "card-1" && content == jcode_harness_api::inline_html::RECEIPT)));
        }
        assert_eq!(*observed.html_offers.lock().unwrap(), [true, true, false]);
    }

    #[tokio::test]
    async fn gateway_retries_context_overflow_and_saves_reduced_history() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        for error in [
            "Stream error: invalid_request_error (context_length_exceeded): Your input exceeds the context window of this model.",
            "Anthropic API error (400 Bad Request): prompt is too long: 1478156 tokens > 1000000 maximum",
        ] {
            let observed = Arc::new(ObservingProvider {
                reject_first: Some(error),
                ..Default::default()
            });
            let mut session = Session::create(None, None);
            session.use_external_store();
            for i in 0..41 {
                let role = if i % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                };
                session.add_message(
                    role.clone(),
                    text_message(role, format!("turn {i}")).content,
                );
            }
            let registry = crate::serverless_runtime::serverless_registry(observed.clone()).await;
            let mut agent = Agent::new_with_session(observed.clone(), registry, session, None);
            let result = execute(&mut agent, None).await.unwrap();
            assert_eq!(result.response, "native answer");
            let requests = observed.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert!(requests[1].0.len() < requests[0].0.len());
            let saved = result.context.unwrap().history;
            assert!(saved.len() < requests[0].0.len());
            assert!(saved.iter().any(|m| m.to_string().contains("turn 40")));
            assert!(saved.last().unwrap().to_string().contains("native answer"));
        }
    }

    #[tokio::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "serialize test storage while tenant-scoped turns are awaited"
    )]
    async fn gateway_provider_receives_native_history_and_legacy_second_turn_is_tenant_scoped() {
        let _guard = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
        crate::env::set_var("JCODE_HOME", home.path());
        crate::config::Config::invalidate_cache();
        let storage = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("native-conversation-test"));
        let tenant_a = TenantId::remote("conversation-a").unwrap();
        let tenant_b = TenantId::remote("conversation-b").unwrap();
        let grant_a = signer.issue(&tenant_a, "anthropic", 60);
        let grant_b = signer.issue(&tenant_b, "anthropic", 60);
        let observed = ObservingProvider {
            tool_first: true,
            ..Default::default()
        };
        let observed_factory = observed.clone();
        let factory: crate::serverless_runtime::ProviderFactory =
            Arc::new(move |_, _| Ok(Arc::new(observed_factory.clone())));
        let gateway = crate::serverless_runtime::start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            storage.path().to_path_buf(),
            "http://127.0.0.1:1".into(),
            signer,
            factory,
        )
        .await
        .unwrap();
        let url = format!("http://{}/v1/sessions/same-session/turn", gateway.addr());
        let original: Vec<Message> = serde_json::from_value(serde_json::json!([
            {"role":"user", "content":[{"type":"text", "text":"first original prompt"}]},
            {"role":"assistant", "content":[{"type":"tool_use", "id":"read-1", "name":"read", "input":{"file_path":"image.png"}, "thought_signature":"signature"}]},
            {"role":"user", "content":[{"type":"tool_result", "tool_use_id":"read-1", "content":"unmodified tool result"}, {"type":"image", "media_type":"image/png", "data":"history-image"}]},
            {"role":"assistant", "content":[{"type":"text", "text":"first original answer"}]},
            {"role":"user", "content":[{"type":"text", "text":"second native prompt"}, {"type":"image", "media_type":"image/png", "data":"current-image"}]}
        ])).unwrap();
        let (prompt, context) = crate::serverless_client::conversation::prepare_turn(
            &original,
            "tenant A custom system",
        )
        .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .post(&url)
            .header(GRANT_HEADER, grant_a.expose())
            .json(&TurnRequest {
                plan_title: None,
                prompt,
                provider: "anthropic".into(),
                context: Some(context),
            })
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        assert!(status.is_success(), "{status}: {body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["response"],
            "native answer"
        );
        {
            let requests = observed.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            let actual = &requests[0].0;
            assert!(
                actual.windows(original.len()).any(|window| {
                    window.iter().zip(&original).all(|(a, b)| {
                        a.role == b.role
                            && serde_json::to_value(&a.content).unwrap()
                                == serde_json::to_value(&b.content).unwrap()
                    })
                }),
                "provider did not receive the original native message sequence"
            );
            assert_eq!(requests[0].1, "tenant A custom system");
        }
        // The relay only received the final text, never the gateway's env tool
        // round. Its next complete() must extend native gateway history rather
        // than replace it with this text-only local view.
        let mut relay = original.clone();
        relay[0].timestamp = Some(chrono::Utc::now());
        relay.push(text_message(Role::Assistant, "native answer".into()));
        relay.push(text_message(Role::User, "relay follow-up".into()));
        let (prompt, context) =
            crate::serverless_client::conversation::prepare_turn(&relay, "tenant A custom system")
                .unwrap();
        let response = client
            .post(&url)
            .header(GRANT_HEADER, grant_a.expose())
            .json(&TurnRequest {
                plan_title: None,
                prompt,
                provider: "anthropic".into(),
                context: Some(context),
            })
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{}",
            response.text().await.unwrap()
        );
        {
            let requests = observed.requests.lock().unwrap();
            assert_eq!(requests.len(), 3);
            let actual = &requests[2].0;
            assert!(
                actual
                    .iter()
                    .flat_map(|message| message.content.iter())
                    .any(|block| matches!(block,
                ContentBlock::ToolUse { id, name, .. } if id == "gateway-env-1" && name == "env"))
            );
            assert!(
                actual
                    .iter()
                    .flat_map(|message| message.content.iter())
                    .any(|block| matches!(block,
                ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "gateway-env-1"))
            );
            let value = serde_json::to_value(actual).unwrap().to_string();
            assert!(value.contains("current-image"));
            assert!(value.contains("relay follow-up"));
        }
        // Prompt-only clients must continue the stored native transcript too.
        let response = client
            .post(&url)
            .header(GRANT_HEADER, grant_a.expose())
            .json(&serde_json::json!({"prompt":"legacy follow-up"}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{}",
            response.text().await.unwrap()
        );
        {
            let requests = observed.requests.lock().unwrap();
            assert_eq!(requests.len(), 4);
            let value = serde_json::to_value(&requests[3].0).unwrap().to_string();
            for expected in [
                "first original prompt",
                "unmodified tool result",
                "history-image",
                "current-image",
                "native answer",
                "legacy follow-up",
                "gateway-env-1",
            ] {
                assert!(value.contains(expected), "lost {expected} on second turn");
            }
            assert_eq!(requests[3].1, "tenant A custom system");
        }
        // Identical public session ids never select another tenant's transcript.
        let response = client
            .post(&url)
            .header(GRANT_HEADER, grant_b.expose())
            .json(&serde_json::json!({"prompt":"tenant B first turn"}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{}",
            response.text().await.unwrap()
        );
        let requests = observed.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        let value = serde_json::to_value(&requests[4].0).unwrap().to_string();
        assert!(value.contains("tenant B first turn"));
        assert!(!value.contains("unmodified tool result"));
        assert!(!value.contains("current-image"));
        assert!(!requests[4].1.contains("tenant A custom system"));
    }

    #[test]
    fn legacy_transcript_fallback_and_explicit_empty_history() {
        let _guard = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
        crate::env::set_var("JCODE_HOME", home.path());
        let root = tempfile::tempdir().unwrap();
        let ctx = TenantContext::hosted(
            TenantId::remote("legacy").unwrap(),
            root.path(),
            "http://127.0.0.1:1",
            &jcode_serverless::auth_proxy::TenantGrantSigner::new(SecretString::new("grant")),
            "test",
            60,
        )
        .unwrap();
        ctx.store()
            .write_scoped(
                "sessions/shared.json",
                br#"{"turns":[{"prompt":"old prompt","response":"old answer"}]}"#,
            )
            .unwrap();
        let mut session = Session::create(None, None);
        let mut req = TurnRequest {
            plan_title: None,
            prompt: "new prompt".into(),
            provider: "anthropic".into(),
            context: None,
        };
        restore(&ctx, "shared", &req, &mut session).unwrap();
        assert_eq!(session.messages.len(), 3);
        req.context = Some(TurnContext {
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
            history: Vec::new(),
            system: None,
            current_message: None,
        });
        restore(&ctx, "shared", &req, &mut session).unwrap();
        assert_eq!(session.messages.len(), 1);
        assert!(session.system_prompt.is_none());
        ctx.store()
            .write_scoped("sessions/shared.json", b"corrupt")
            .unwrap();
        req.context = None;
        assert!(restore(&ctx, "shared", &req, &mut session).is_err());

        let baseline = serde_json::json!([
            {"role":"user", "content":[{"type":"text", "text":"old prompt"}]},
            {"role":"assistant", "content":[{"type":"text", "text":"old answer"}]}
        ]);
        let native = serde_json::json!([
            {"role":"user", "content":[{"type":"text", "text":"old prompt"}]},
            {"role":"assistant", "content":[{"type":"tool_use", "id":"native-only", "name":"env", "input":{"action":"list"}}]},
            {"role":"user", "content":[{"type":"tool_result", "tool_use_id":"native-only", "content":"native-only result"}]},
            {"role":"assistant", "content":[{"type":"text", "text":"old answer"}]}
        ]);
        ctx.store()
            .write_scoped(
                "sessions/shared.json",
                &serde_json::to_vec(&serde_json::json!({
                    "turns": [{"prompt":"old prompt", "response":"old answer"}],
                    "context": {"history": native, "system":"saved system"},
                    "relay_history": baseline,
                }))
                .unwrap(),
            )
            .unwrap();
        req.context = Some(TurnContext {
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
            history: baseline.as_array().unwrap().clone(),
            system: Some("current system".into()),
            current_message: None,
        });
        restore(&ctx, "shared", &req, &mut session).unwrap();
        assert_eq!(
            session.messages.len(),
            5,
            "matching relay baseline must retain native tools"
        );
        assert_eq!(session.system_prompt.as_deref(), Some("current system"));

        // New relay-side reminders extend native history, not the lossy view.
        req.context
            .as_mut()
            .unwrap()
            .history
            .push(serde_json::json!({
                "role":"user", "content":[{"type":"text", "text":"new relay reminder"}]
            }));
        restore(&ctx, "shared", &req, &mut session).unwrap();
        assert_eq!(session.messages.len(), 6);

        req.context.as_mut().unwrap().history[0]["content"][0]["text"] = "edited prefix".into();
        restore(&ctx, "shared", &req, &mut session).unwrap();
        assert_eq!(
            session.messages.len(),
            4,
            "edited prefix starts a new history"
        );
        assert!(
            !serde_json::to_string(&session.messages)
                .unwrap()
                .contains("native-only")
        );

        req.context.as_mut().unwrap().history = baseline.as_array().unwrap()[..1].to_vec();
        restore(&ctx, "shared", &req, &mut session).unwrap();
        assert_eq!(
            session.messages.len(),
            2,
            "truncated history must not reuse future native rounds"
        );
        req.context.as_mut().unwrap().history.clear();
        req.context.as_mut().unwrap().system = None;
        restore(&ctx, "shared", &req, &mut session).unwrap();
        assert_eq!(session.messages.len(), 1);
        assert!(session.system_prompt.is_none());
    }
}
