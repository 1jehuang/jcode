use super::*;
use std::os::unix::fs::PermissionsExt;
use tokio_stream::StreamExt;

fn fake() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("agy");
    let pending = dir.path().join("agy.pending");
    std::fs::write(&pending, r##"#!/usr/bin/env python3
import json, os, pathlib, sys, time
root = pathlib.Path(__file__).parent
def send(value): print(json.dumps(value), flush=True)
def update(session, text):
    send({'jsonrpc':'2.0','method':'session/update','params':{'sessionId':session,'update':{'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':text}}}})
for line in sys.stdin:
    req = json.loads(line)
    with (root/'requests').open('a') as f: f.write(json.dumps(req)+'\n')
    method, p = req['method'], req['params']
    result = {}
    if method == 'initialize':
        result = {'protocolVersion':1,'agentCapabilities':{'loadSession':not (root/'unsupported').exists()}}
    elif method == 'session/new':
        assert p['mcpServers'] == []
        session = 'official-'+str(os.getpid())
        (root/session).write_text(p['cwd'])
        result = {'sessionId':session}
        if (root/'block-save').exists():
            (root/'session-state').write_text('not a directory')
    elif method == 'session/load':
        assert p['mcpServers'] == []
        assert (root/p['sessionId']).read_text() == p['cwd']
        for _ in range(100):
            update(p['sessionId'], 'OLD TRANSCRIPT MUST NOT REPLAY')
        if (root/'fail-load').exists():
            send({'jsonrpc':'2.0','id':req['id'],'error':{'code':-32000,'message':'synthetic restore failure'}})
            continue
    elif method == 'session/prompt':
        # A process crash or cancellation can happen now. The ID must already
        # have reached durable storage before any task was sent.
        mappings = [json.loads(f.read_text()) for f in (root/'session-state').glob('*.json')]
        assert any(m['sessionId'] == p['sessionId'] for m in mappings), 'not persisted before first prompt'
        assert len(p['prompt']) == 1 and p['prompt'][0]['type'] == 'text'
        text = p['prompt'][0]['text']
        if text == 'busy':
            send({'jsonrpc':'2.0','id':req['id'],'error':{'code':-32603,'message':'upstream error','data':{'status':503}}})
            continue
        if text == 'fail-prompt':
            send({'jsonrpc':'2.0','id':req['id'],'error':{'code':-32000,'message':'synthetic prompt failure'}})
            continue
        update(p['sessionId'], text)
        if text == 'stall':
            while True: time.sleep(60)
        result = {'stopReason':'end_turn','usage':{'inputTokens':21,'outputTokens':6,'cachedReadTokens':8}}
    else:
        raise AssertionError(method)
    send({'jsonrpc':'2.0','id':req['id'],'result':result})
"##).unwrap();
    std::fs::set_permissions(&pending, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Publish only the closed, fully written executable, never an in-place write.
    std::fs::rename(pending, script).unwrap();
    dir
}

fn provider(dir: &std::path::Path) -> AntigravityProvider {
    let mut provider = AntigravityProvider::new();
    provider.test_command = Some(dir.join("agy"));
    provider.set_working_dir(dir);
    provider.set_session_id("app-one");
    provider.set_model("default").unwrap();
    provider
}

fn requests(dir: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("requests"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

async fn turn(provider: &AntigravityProvider, task: &str) -> Result<Vec<StreamEvent>> {
    let mut stream = provider
        .complete(
            &[
                Message::user("JCODE HISTORY MUST NOT REPLAY"),
                Message::user(task),
            ],
            &[],
            "JCODE SYSTEM MUST NOT REPLAY",
            None,
        )
        .await?;
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event?);
    }
    Ok(events)
}

fn text(events: Vec<StreamEvent>) -> String {
    events
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::TextDelta(text) => Some(text),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn durable_mapping_restores_in_new_provider_without_replaying_transcript() {
    let dir = fake();
    let first = provider(dir.path());
    assert_eq!(text(turn(&first, "first").await.unwrap()), "first");
    drop(first);
    let second = provider(dir.path());
    assert_eq!(text(turn(&second, "second").await.unwrap()), "second");
    let log = requests(dir.path());
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/new").count(),
        1
    );
    let load = log.iter().find(|r| r["method"] == "session/load").unwrap();
    let prompts: Vec<_> = log
        .iter()
        .filter(|r| r["method"] == "session/prompt")
        .collect();
    assert_eq!(prompts.len(), 2);
    assert_eq!(
        load["params"]["sessionId"],
        prompts[0]["params"]["sessionId"]
    );
    assert_eq!(load["params"]["cwd"], dir.path().to_str().unwrap());
    assert_eq!(load["params"]["mcpServers"], json!([]));
    let mappings: Vec<_> = std::fs::read_dir(dir.path().join("session-state"))
        .unwrap()
        .collect();
    assert_eq!(mappings.len(), 1);
    let path = mappings[0].as_ref().unwrap().path();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["scope"]["appSessionId"], "app-one");
    assert_eq!(
        saved["scope"]["executable"],
        dir.path().join("agy").to_str().unwrap()
    );
    assert_eq!(saved.as_object().unwrap().len(), 3);
    let log = serde_json::to_string(&log).unwrap();
    assert!(!log.contains("JCODE HISTORY"));
    assert!(!log.contains("JCODE SYSTEM"));
}

#[tokio::test]
async fn restore_failure_preserves_mapping_and_sends_no_prompt_or_new() {
    let dir = fake();
    turn(&provider(dir.path()), "first").await.unwrap();
    std::fs::write(dir.path().join("fail-load"), "").unwrap();
    let error = turn(&provider(dir.path()), "must not send")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("session/load"));
    let log = requests(dir.path());
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/new").count(),
        1
    );
    assert_eq!(
        log.iter()
            .filter(|r| r["method"] == "session/prompt")
            .count(),
        1
    );
    std::fs::remove_file(dir.path().join("fail-load")).unwrap();
    assert_eq!(
        text(turn(&provider(dir.path()), "retry").await.unwrap()),
        "retry"
    );
}

#[tokio::test]
async fn unsupported_restore_never_silently_starts_empty_context() {
    let dir = fake();
    turn(&provider(dir.path()), "first").await.unwrap();
    std::fs::write(dir.path().join("unsupported"), "").unwrap();
    let error = turn(&provider(dir.path()), "must not send")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("loadSession"));
    let log = requests(dir.path());
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/new").count(),
        1
    );
    assert_eq!(
        log.iter()
            .filter(|r| r["method"] == "session/prompt")
            .count(),
        1
    );
    assert!(!log.iter().any(|r| r["method"] == "session/load"));
}

#[tokio::test]
async fn cancelled_turn_reconnects_by_load_and_only_sends_next_input() {
    let dir = fake();
    let provider = provider(dir.path());
    let mut stream = provider
        .complete(&[Message::user("stall")], &[], "", None)
        .await
        .unwrap();
    assert!(
        matches!(stream.next().await.unwrap().unwrap(), StreamEvent::TextDelta(s) if s == "stall")
    );
    drop(stream);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if provider.agent.lock().await.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        text(turn(&provider, "after cancellation").await.unwrap()),
        "after cancellation"
    );
    assert!(provider.context_lost.read().unwrap().is_empty());
    let log = requests(dir.path());
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/new").count(),
        1
    );
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/load").count(),
        1
    );
    let prompts: Vec<_> = log
        .iter()
        .filter(|r| r["method"] == "session/prompt")
        .collect();
    assert_eq!(prompts.len(), 2);
    assert_eq!(
        prompts[1]["params"]["prompt"],
        json!([{"type":"text","text":"after cancellation"}])
    );
    assert_eq!(
        prompts[0]["params"]["sessionId"],
        prompts[1]["params"]["sessionId"]
    );
}

#[tokio::test]
async fn failed_prompt_reconnects_by_load_without_replaying_failed_input() {
    let dir = fake();
    let provider = provider(dir.path());
    assert!(turn(&provider, "fail-prompt").await.is_err());
    assert_eq!(text(turn(&provider, "next").await.unwrap()), "next");
    let log = requests(dir.path());
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/new").count(),
        1
    );
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/load").count(),
        1
    );
    assert_eq!(
        log.iter()
            .filter(|r| r["method"] == "session/prompt")
            .count(),
        2
    );
}

#[tokio::test]
async fn canonical_cwd_and_application_sessions_are_isolated_and_restorable() {
    let dir = fake();
    let provider = provider(dir.path());
    turn(&provider, "cwd-one").await.unwrap();
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    provider.set_working_dir(&other);
    turn(&provider, "cwd-two").await.unwrap();
    provider.set_working_dir(&dir.path().join("other/.."));
    assert_eq!(
        text(turn(&provider, "cwd-one-again").await.unwrap()),
        "cwd-one-again"
    );
    provider.set_session_id("app-two");
    turn(&provider, "new-app").await.unwrap();
    provider.set_session_id("app-one");
    turn(&provider, "old-app").await.unwrap();
    let log = requests(dir.path());
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/new").count(),
        3
    );
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/load").count(),
        2
    );
    let prompts: Vec<_> = log
        .iter()
        .filter(|r| r["method"] == "session/prompt")
        .collect();
    assert_ne!(
        prompts[0]["params"]["sessionId"],
        prompts[1]["params"]["sessionId"]
    );
    assert_eq!(
        prompts[0]["params"]["sessionId"],
        prompts[2]["params"]["sessionId"]
    );
    assert_ne!(
        prompts[0]["params"]["sessionId"],
        prompts[3]["params"]["sessionId"]
    );
    assert_eq!(
        prompts[0]["params"]["sessionId"],
        prompts[4]["params"]["sessionId"]
    );
}

#[tokio::test]
async fn changed_official_executable_cannot_attach_to_another_agents_session() {
    let dir = fake();
    turn(&provider(dir.path()), "first").await.unwrap();
    let other = dir.path().join("other-agy");
    std::fs::copy(dir.path().join("agy"), &other).unwrap();
    let mut next = provider(dir.path());
    next.test_command = Some(other);
    turn(&next, "new executable").await.unwrap();
    let log = requests(dir.path());
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/new").count(),
        2
    );
    assert!(!log.iter().any(|r| r["method"] == "session/load"));
}

#[tokio::test]
async fn malformed_mapping_and_persist_failure_send_no_prompt() {
    let dir = fake();
    turn(&provider(dir.path()), "first").await.unwrap();
    let saved = std::fs::read_dir(dir.path().join("session-state"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(saved, "broken").unwrap();
    assert!(turn(&provider(dir.path()), "must not send").await.is_err());
    assert_eq!(
        requests(dir.path())
            .iter()
            .filter(|r| r["method"] == "session/prompt")
            .count(),
        1
    );

    let dir = fake();
    std::fs::write(dir.path().join("block-save"), "").unwrap();
    let error = turn(&provider(dir.path()), "must not send")
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Persist Antigravity ACP session")
    );
    assert!(
        requests(dir.path())
            .iter()
            .any(|r| r["method"] == "session/new")
    );
    assert!(
        !requests(dir.path())
            .iter()
            .any(|r| r["method"] == "session/prompt")
    );
}

#[tokio::test]
async fn upstream_busy_keeps_live_session_without_replay_and_reports_actual_usage() {
    let dir = fake();
    std::fs::write(dir.path().join("unsupported"), "").unwrap();
    let p = provider(dir.path());
    assert!(
        turn(&p, "busy")
            .await
            .unwrap_err()
            .to_string()
            .contains("HTTP 503")
    );
    let events = turn(&p, "next").await.unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        StreamEvent::TokenUsage {
            input_tokens: Some(21),
            output_tokens: Some(6),
            cache_read_input_tokens: Some(8),
            cache_creation_input_tokens: None
        }
    )));
    let log = requests(dir.path());
    assert_eq!(
        log.iter().filter(|r| r["method"] == "session/new").count(),
        1
    );
    assert_eq!(
        log.iter()
            .filter(|r| r["method"] == "session/prompt")
            .count(),
        2
    );
}
