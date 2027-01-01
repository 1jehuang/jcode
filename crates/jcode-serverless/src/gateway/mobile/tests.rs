use super::*;
use crate::{SecretString, TenantId, gateway::handoff};
use serde_json::json;
use std::{path::Path, sync::Arc};

const OLD: &str = "session_exec-fox_1790191044353_621ff7b98fbf962b";

struct Client {
    ctx: TenantContext,
    active: Arc<TurnCancellations>,
}

impl Client {
    fn new(root: &Path, owner: &str) -> Self {
        Self {
            ctx: TenantContext::remote(
                TenantId::remote(owner).unwrap(),
                root,
                "unused",
                SecretString::new("header-only"),
            )
            .unwrap(),
            active: Arc::default(),
        }
    }

    fn request(&self, body: Value) -> Result<Value> {
        let route = |method: &str, model: &str, available| ModelRouteInfo {
            api_method: method.into(),
            model: model.into(),
            available,
            provider: "Display label".into(),
            detail: String::new(),
            usage: None,
        };
        let routes = vec![
            route("serverless:anthropic", "claude-sonnet-4-6", true),
            route("serverless:openai", "gpt-6", true),
            route("serverless:openai", "disabled", false),
        ];
        let out = request(
            &self.ctx,
            "anthropic",
            serde_json::from_value(body)?,
            &self.active,
            routes,
        )?;
        let _: ApiEvent = serde_json::from_value(out["event"].clone())?;
        Ok(out)
    }

    fn event(&self, body: Value) -> Value {
        self.request(body).unwrap()["event"].take()
    }

    fn create(&self) -> String {
        self.event(json!({"req":"create_session"}))["session"]["session_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn save(&self, id: &str, record: Value) {
        self.ctx
            .store()
            .write_scoped(
                format!("sessions/{id}.json"),
                &serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
    }
}

fn prior(prompt: &str) -> Value {
    json!({"turns":[{"prompt":prompt, "response":"reply"}], "last_turn_id":"private-id"})
}

#[test]
fn a_draining_owner_needs_a_scoped_pending_identity_and_a_live_lease() -> Result<()> {
    let root = tempfile::tempdir()?;
    let client = Client::new(root.path(), "a");
    let id = client.create();
    client.save(&id, prior("previous"));
    let turn = uuid::Uuid::new_v4().to_string();
    let checkpoint = json!({"tenant_id":"a","session_id":id,"provider":"openai",
        "prompt":"private prompt", "unfinished":true, "pending_turn_id":turn,
        "turn_clock":[turn, 1700000000123_u64]});
    let save = |cp: &Value| client.save(&format!("{id}.checkpoint"), cp.clone());
    let attach = || client.request(json!({"req":"attach_session", "session_id":id}));
    save(&checkpoint);
    assert!(attach()?.get("active_turn_id").is_none());
    let lease = handoff::Lease::acquire(&client.ctx, &id)?.unwrap();
    let active = attach()?;
    assert_eq!(active["active_turn_id"], turn);
    assert_eq!(active["active_turn_started_at_ms"], 1700000000123_u64);
    assert!(active.get("execution_environments").is_none());
    assert!(!active.to_string().contains("private prompt"));
    for key in ["tenant_id", "session_id"] {
        let mut cp = checkpoint.clone();
        cp[key] = "unrelated".into();
        save(&cp);
        assert!(attach().is_err());
    }
    for (key, value) in [
        ("unfinished", json!(false)),
        ("pending_turn_id", json!(null)),
        ("pending_turn_id", json!("not-a-turn")),
        ("provider", json!("worker")),
        ("pending_dispatch", json!(turn)),
    ] {
        let mut cp = checkpoint.clone();
        cp[key] = value;
        save(&cp);
        assert!(attach()?.get("active_turn_id").is_none(), "{key}");
    }
    let mut mismatched = checkpoint.clone();
    mismatched["turn_clock"][0] = "different".into();
    save(&mismatched);
    assert!(attach()?.get("active_turn_started_at_ms").is_none());
    save(&checkpoint);
    drop(lease);
    let idle = attach()?;
    assert!(idle.get("active_turn_id").is_none());
    assert_eq!(idle["event"]["session"]["status"], "idle");
    Ok(())
}

#[test]
fn list_bounds_work_and_recovers_first_turn_without_disclosing_its_checkpoint() {
    use std::time::{Duration, UNIX_EPOCH};
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    for n in 0..105 {
        let id = format!("session_exec-old_{n}");
        client.save(&id, prior("old"));
        client
            .ctx
            .store()
            .scoped_lock_file(format!("sessions/{id}.json"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1000 + n))
            .unwrap();
    }
    client.save(
        "session_exec-blank",
        json!({"turns":[{"prompt":"  ","response":""}]}),
    );
    client.save(
        "session_exec-invalid",
        json!({"turns":[{"prompt":"bad","response":"x"}],"context":{"history":"invalid"}}),
    );
    let id = client.create();
    client.save(&format!("{id}.checkpoint"), json!({"prompt":"private"}));
    let list =
        |limit| client.event(json!({"req":"list_sessions", "limit":limit}))["sessions"].take();
    assert_eq!(list(0), json!([]));
    assert_eq!(list(500).as_array().unwrap().len(), 100);
    assert_eq!(list(1)[0]["session_id"], "session_exec-old_104");
    let _turn = client.active.register("a", &id, "private-token").unwrap();
    let running = list(1);
    assert_eq!(running[0]["session_id"], id);
    assert_eq!(running[0]["status"], "running");
    assert!(!running.to_string().contains("private"));
}

#[test]
fn compacted_history_uses_display_pairs_not_private_summary_and_binds_legacy_provider() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    client.save(OLD, json!({"turns":[{"prompt":"old","response":"first"},{"prompt":"new","response":"last"}],
        "context":{"history":[
            {"role":"user","content":[{"type":"text","text":"## Previous Conversation Summary\n\nprivate\n\n---\n\n"}]},
            {"role":"user","content":[{"type":"text","text":"new"}]},
            {"role":"assistant","content":[{"type":"text","text":"last"}]}
        ]}}));
    client.event(json!({"req":"attach_session", "session_id":OLD}));
    let history = client.event(json!({"req":"get_history", "session_id":OLD}));
    assert!(!history.to_string().contains("private"));
    assert_eq!(history["messages"].as_array().unwrap().len(), 4);
    assert_eq!(history["messages"][0]["content"], "old");
    assert_eq!(history["messages"][3]["content"], "last");
    let input =
        serde_json::from_value(json!({"req":"send_message", "session_id":OLD, "content":"next"}))
            .unwrap();
    assert!(prepare_turn(&client.ctx, "openai", input).is_err());
}

#[test]
fn compacted_mid_turn_restores_the_prompt_before_its_tools_even_after_a_follow_up() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    let id = client.create();
    let message = |role, text| json!({"role":role,"content":[{"type":"text","text":text}]});
    let mut saved = json!({
        "turns":[{"prompt":"first", "response":"earlier"},
                 {"prompt":"run<system-reminder>private", "response":"finished"}],
        "context":{"history":[
            {"role":"user","content":[{"type":"open_a_i_compaction","encrypted_content":"private"}]},
            {"role":"assistant","content":[{"type":"tool_use","id":"c","name":"todo","input":{"update":[]}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"c","content":"receipt"}]},
            message("assistant", "progress"), message("assistant", "finished")
        ]},
        "relay_history":[message("user", "private"),message("assistant", "finished")]
    });
    let read = |value: &Value| {
        client.save(&id, value.clone());
        let event = client.event(json!({"req":"get_history", "session_id":id}));
        assert!(!event.to_string().contains("private"));
        event["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["content"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let mut expected = vec!["first", "earlier", "run", "receipt", "progress", "finished"];
    assert_eq!(read(&saved), expected);
    saved["turns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"prompt":"next","response":"reply"}));
    saved["context"]["history"]
        .as_array_mut()
        .unwrap()
        .extend([message("user", "next"), message("assistant", "reply")]);
    expected.extend(["next", "reply"]);
    assert_eq!(read(&saved), expected);
    let peek = client.event(json!({"req":"peek_session", "session_id":id, "limit":3}));
    assert_eq!(peek["messages"].as_array().unwrap().len(), 3);
    assert_eq!(peek["messages"][0]["content"], "finished");

    // A matched follow-up alone isn't evidence about the earlier partial turn.
    saved["turns"][1]["response"] = json!("unrelated");
    assert_eq!(read(&saved), &expected[3..]);
    saved["turns"][1]["response"] = json!("finished");
    saved["turns"][2]["prompt"] = json!("unrelated");
    assert_eq!(read(&saved), &expected[3..]);

    // An active follow-up has an input but no stored reply yet.
    saved["turns"][2] = json!({"prompt":"next", "response":""});
    let history = saved["context"]["history"].as_array_mut().unwrap();
    history.pop();
    history.last_mut().unwrap()["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"image", "media_type":"image/png", "data":"AQID"}));
    assert_eq!(read(&saved), &expected[..7]);
    let event = client.event(json!({"req":"get_history", "session_id":id}));
    assert_eq!(event["images"][0]["anchor"]["ordinal"], 2);

    saved["turns"][1]["prompt"] = json!("<system-reminder>private");
    assert_eq!(
        read(&saved),
        [
            "first", "earlier", "receipt", "progress", "finished", "next"
        ]
    );
    saved["context"]["history"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    assert_eq!(read(&saved), &expected[3..7]);
}

#[test]
fn compacted_repeated_prompts_match_from_the_newest_turn() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    let id = client.create();
    client.save(&id, json!({
        "turns":[{"prompt":"again","response":"done"},{"prompt":"again","response":"done"}],
        "context":{"history":[
            {"role":"user","content":[{"type":"text","text":"## Previous Conversation Summary\n\nprivate\n\n---\n\n"}]},
            {"role":"user","content":[{"type":"text","text":"again"}]},
            {"role":"assistant","content":[{"type":"text","text":"done"}]}
        ]}
    }));
    let history = client.event(json!({"req":"get_history", "session_id":id}));
    assert_eq!(history["messages"].as_array().unwrap().len(), 4);
    assert_eq!(history["messages"][0], history["messages"][2]);
    assert_eq!(history["messages"][1], history["messages"][3]);
}

#[test]
fn parallel_preferences_do_not_clobber_each_other() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    let id = client.create();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            client.event(json!({"req":"set_reasoning_effort", "session_id":id, "effort":"high"}));
        });
        start.wait();
        client.event(json!({"req":"rename_session", "session_id":id, "title":"kept"}));
    });
    let settings = Settings::load(&client.ctx, &id, "anthropic").unwrap();
    assert_eq!(settings.title.as_deref(), Some("kept"));
    assert_eq!(settings.reasoning_effort.as_deref(), Some("high"));
}

#[test]
fn create_attach_and_ping_do_not_materialize_a_workspace_or_fake_a_conversation() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    assert_eq!(client.event(json!({"req":"ping"}))["ev"], "pong");
    let hello = |version| {
        client.event(
            json!({"req":"hello", "client":"phone", "min_version":version, "max_version":version}),
        )
    };
    assert_eq!(hello(1)["ev"], "hello_ok");
    assert_eq!(hello(2)["code"], "unsupported_version");
    let id = client.create();
    let (time, nonce) = id
        .strip_prefix("session_exec-chat-v1_")
        .unwrap()
        .split_once('_')
        .unwrap();
    assert!(time.len() == 13 && time.parse::<u64>().is_ok());
    assert!(nonce.len() == 32 && uuid::Uuid::parse_str(nonce).is_ok());
    let session = client.event(json!({"req":"attach_session", "session_id":id}));
    assert_eq!(session["session"]["status"], "idle");
    assert_eq!(session["session"]["transcript_bytes"], 0);
    assert!(session["session"].get("working_dir").is_none());
    assert!(
        client
            .ctx
            .store()
            .read_optional(format!("sessions/{id}.json"))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        client.event(json!({"req":"list_sessions"}))["sessions"],
        json!([])
    );
    assert_eq!(
        client.event(json!({"req":"get_history", "session_id":id}))["messages"],
        json!([])
    );
    assert!(
        client
            .request(json!({"req":"create_session", "system_prompt":"no"}))
            .is_err()
    );
    assert!(
        client
            .request(json!({"req":"create_session", "read_only":true}))
            .is_err()
    );
    for path in [
        "",
        ".",
        "/home/jcode2",
        "/tmp",
        "/home/jcode/",
        "/home/jcode/.",
        "/home/jcode/a/../x",
        "/home/jcode//x",
        "/home/jcode/a\n",
        "/home/jcode/a\\b",
    ] {
        assert!(
            client
                .request(json!({"req":"create_session", "working_dir":path}))
                .is_err(),
            "{path:?}"
        );
    }
    assert!(
        client
            .request(json!({"req":"create_session", "working_dir":"/home/jcode"}))
            .is_ok()
    );
}

#[test]
fn tenant_and_namespace_scoping_includes_active_tokens_and_legacy_transcripts() {
    let root = tempfile::tempdir().unwrap();
    let a = Client::new(root.path(), "a");
    let mut b = Client::new(root.path(), "b");
    b.active = a.active.clone();
    let id = a.create();
    a.save(OLD, prior("A only"));
    b.save(OLD, prior("B only"));
    a.save("session_laptop", prior("wrong namespace"));
    a.save(
        "session_exec-checkpoint.checkpoint",
        prior("not a transcript"),
    );
    a.save("session_exec-blank", json!({"turns":[]}));
    a.save("session_exec-not-transcript", json!({"messages":[]}));
    let _b = b.active.register("b", OLD, "b-turn").unwrap();
    let _different = a.active.register("a", &id, "different-turn").unwrap();
    let attach = json!({"req":"attach_session", "session_id":OLD});
    assert!(
        a.request(attach.clone())
            .unwrap()
            .get("active_turn_id")
            .is_none()
    );
    assert_eq!(
        b.request(attach.clone()).unwrap()["active_turn_id"],
        "b-turn"
    );
    assert!(
        b.request(attach.clone())
            .unwrap()
            .get("active_turn_started_at_ms")
            .is_none()
    );
    let _a = a.active.register("a", OLD, "a-turn").unwrap();
    _a.progress.started_at_ms.set(1700000000123).unwrap();
    let attached = a.request(attach).unwrap();
    assert_eq!(attached["active_turn_id"], "a-turn");
    assert_eq!(attached["active_turn_started_at_ms"], 1700000000123_u64);
    assert_eq!(attached["event"]["session"]["status"], "running");
    let history = a
        .request(json!({"req":"get_history", "session_id":OLD}))
        .unwrap();
    assert_eq!(history["active_turn_id"], "a-turn");
    assert_eq!(
        history["active_turn_started_at_ms"],
        attached["active_turn_started_at_ms"]
    );
    assert_eq!(
        history["event"]["messages"],
        json!([{"role":"user","content":"A only"}, {"role":"assistant","content":"reply"}])
    );
    let peek = a
        .request(json!({"req":"peek_session", "session_id":OLD, "limit":1}))
        .unwrap();
    assert!(peek.get("active_turn_id").is_none());
    assert!(peek.get("active_turn_started_at_ms").is_none());
    assert_eq!(peek["event"]["messages"].as_array().unwrap().len(), 1);
    drop(_different);
    let list = a.request(json!({"req":"list_sessions"})).unwrap();
    assert!(!list.to_string().contains("turn"));
    assert_eq!(list["event"]["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(list["event"]["sessions"][0]["title"], "A only");
    for invalid in [
        "session_laptop",
        "session_exec-../../b",
        "session_exec-checkpoint.checkpoint",
        "session_exec-blank",
        "session_exec-not-transcript",
        "session_exec-unknown",
    ] {
        assert!(
            a.request(json!({"req":"attach_session","session_id":invalid}))
                .is_err()
        );
    }
    for req in [
        "attach_session",
        "fork_session",
        "get_history",
        "get_runtime_info",
        "clear",
    ] {
        assert!(b.request(json!({"req":req, "session_id":id})).is_err());
    }
}

#[test]
fn passive_info_is_tenant_local_and_never_attributes_a_new_selection() {
    let root = tempfile::tempdir().unwrap();
    let a = Client::new(root.path(), "a");
    let b = Client::new(root.path(), "b");
    for client in [&a, &b] {
        client.save(OLD, prior("chat"));
        client.event(json!({"req":"attach_session", "session_id":OLD}));
    }
    let stored = json!({"turns":1,"total":{"nanos":"123","partial":false},"handoff":false,
        "serving":{"provider":"anthropic", "selected_model":null, "served_model":"claude-sonnet-4-5", "oauth":true}});
    a.ctx
        .store()
        .replace_scoped(
            format!("session-display-v1/{OLD}"),
            &serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
    let runtime = json!({"req":"get_runtime_info", "session_id":OLD});
    let info = json!({"req":"runtime_command", "session_id":OLD, "command":"info", "args":[]});
    let full = a.request(runtime.clone()).unwrap();
    assert_eq!(full["session_api_cost"], stored["total"]);
    assert_eq!(full["execution_environments"], json!([]));
    assert_eq!(full["served_model"], "claude-sonnet-4-5");
    assert_eq!(full["auth_method"], "oauth");
    assert!(
        b.request(runtime)
            .unwrap()
            .get("session_api_cost")
            .is_none()
    );
    assert!(
        b.request(info.clone())
            .unwrap()
            .get("served_model")
            .is_none()
    );
    a.event(json!({"req":"set_model","session_id":OLD,"model":"anthropic:claude-sonnet-4-6"}));
    // A passive read must not decode the (potentially huge) history.
    a.ctx
        .store()
        .replace_scoped(format!("sessions/{OLD}.json"), b"unreadable")
        .unwrap();
    let changed = a.request(info).unwrap();
    assert_eq!(changed["event"]["model"], "claude-sonnet-4-6");
    assert_eq!(changed["event"]["routes"], json!([]));
    assert!(changed.get("served_model").is_none() && changed.get("auth_method").is_none());
    assert_eq!(changed["session_api_cost"], stored["total"]);
    assert!(
        a.request(
            json!({"req":"runtime_command", "session_id":OLD, "command":"info", "args":["extra"]})
        )
        .is_err()
    );
}

#[test]
fn native_history_restores_cards_media_and_filtered_peek_ordinals_without_internal_context() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    let id = client.create();
    let image = json!({"type":"image", "media_type":"image/png", "data":"AQID"});
    let text = |s| json!({"type":"text", "text":s});
    let history = json!([
        {"role":"user","content":[text("before"),image]},
        {"role":"assistant","content":[text("first")]},
        {"role":"user","content":[text("<system-reminder>private") ]},
        {"role":"user","display_role":"system","content":[text("private")]},
        {"role":"user","content":[image,text("look<system-reminder>private")]},
        {"role":"assistant","content":[{"type":"reasoning_trace", "text":"private"},
            {"type":"tool_use", "id":"x", "name":"read", "input":{"path":"a"}, "thought_signature":"private"}]},
        {"role":"user","content":[{"type":"tool_result", "tool_use_id":"x", "content":"shown"},image,text("[Attached image associated with the preceding tool result: private]")]},
        {"role":"assistant","content":[text("do"), {"type":"anthropic_thinking", "thinking":"private", "signature":"private"}, text("ne")]}
    ]);
    client.save(&id, json!({"turns":[{"prompt":"before", "response":"first"}, {"prompt":"look", "response":"done"}],
        "context":{"system":"private", "history":history, "inference_binding":"private"}, "relay_history":[text("private")], "last_turn_id":"private"}));
    let event = client.event(json!({"req":"get_history", "session_id":id}));
    assert!(!event.to_string().contains("private"));
    assert_eq!(event["messages"].as_array().unwrap().len(), 5);
    assert_eq!(event["messages"][2]["content"], "look");
    assert_eq!(event["messages"][4]["content"], "done");
    assert_eq!(
        event["messages"][3],
        json!({"role":"tool", "tool":{"id":"x", "name":"read", "input":{"path":"a"}}, "content":"shown"})
    );
    assert_eq!(event["images"][1]["anchor"]["ordinal"], 1);
    assert_eq!(
        event["images"][2]["anchor"],
        json!({"kind":"tool_call", "id":"x"})
    );
    let peek = client.event(json!({"req":"peek_session", "session_id":id, "limit":3}));
    assert_eq!(peek["images"].as_array().unwrap().len(), 2);
    assert_eq!(peek["images"][0]["anchor"]["ordinal"], 0);
    assert_eq!(peek["images"][1]["history_message_index"], 2);
    let fork = client.event(json!({"req":"fork_session", "session_id":id}));
    assert_eq!(fork["ev"], "session_forked");
    let child = fork["session"]["session_id"].as_str().unwrap();
    assert_ne!(child, id);
    let cloned = client.event(json!({"req":"get_history", "session_id":child}));
    assert_eq!(cloned["messages"], event["messages"]);
    let cloned = client
        .ctx
        .store()
        .read_scoped(format!("sessions/{child}.json"))
        .unwrap();
    let cloned: Value = serde_json::from_slice(&cloned).unwrap();
    assert!(cloned.get("last_turn_id").is_none());
    assert!(cloned["context"]["system"].is_null());
    assert!(cloned["context"]["inference_binding"].is_null());
}

#[test]
fn blank_chat_reports_the_default_without_pinning_it() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    let id = client.create();
    let default = jcode_provider_core::DEFAULT_CLAUDE_MODEL;
    for query in [
        json!({"req":"get_runtime_info", "session_id":id}),
        json!({"req":"runtime_command", "session_id":id, "command":"info", "args":[]}),
    ] {
        let info = client.request(query).unwrap();
        assert_eq!(info["event"]["model"], default);
        assert!(info.get("served_model").is_none());
    }
    let models = client.event(json!({"req":"list_models", "session_id":id}));
    assert_eq!(models["current"], default);

    // Saving another preference must not turn the automatic default into a pin.
    client.event(json!({"req":"set_reasoning_effort", "session_id":id, "effort":"max"}));
    let input = json!({"req":"send_message", "session_id":id, "content":"hello"});
    let (_, turn, dir) = prepare_turn(
        &client.ctx,
        "anthropic",
        serde_json::from_value(input).unwrap(),
    )
    .unwrap();
    assert!(dir.is_none());
    let context = turn.context.unwrap();
    assert!(context.route.is_none());
    assert_eq!(context.allow_model_fallback, Some(true));
    assert_eq!(context.reasoning_effort.as_deref(), Some("max"));
}

#[test]
fn model_selection_only_accepts_discovered_cloud_routes_and_scopes_native_turns() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    let dir = "/home/jcode/Project A";
    let session = client.event(json!({"req":"create_session", "working_dir":dir}));
    let id = session["session"]["session_id"].as_str().unwrap();
    let models = client.event(json!({"req":"list_models", "session_id":id}));
    assert_eq!(
        models["models"],
        json!(["anthropic:claude-sonnet-4-6", "openai:gpt-6"])
    );
    let select = |model| client.request(json!({"req":"set_model", "session_id":id, "model":model}));
    for bad in [
        "gpt-6",
        "openai:disabled",
        "openai:other",
        "openai-oauth:gpt-6",
        "worker:gpt-6",
        "anthropic:gpt-6",
    ] {
        assert!(select(bad).is_err());
    }
    assert_eq!(select("openai:gpt-6").unwrap()["provider"], "openai");
    let effort = |value| {
        client.request(json!({"req":"set_reasoning_effort", "session_id":id, "effort":value}))
    };
    assert!(effort("swarm").is_err());
    assert!(effort("bad").is_err());
    assert!(effort("high").is_ok());
    let info = client
        .request(json!({"req":"get_runtime_info", "session_id":id}))
        .unwrap();
    assert_eq!(info["provider"], "openai");
    assert_eq!(info["event"]["provider"], "serverless");
    assert_eq!(info["event"]["reasoning_effort"], "high");
    assert_eq!(info["event"]["model"], "gpt-6");
    assert_eq!(
        info["event"]["routes"][1]["api_method"],
        "serverless:openai"
    );
    let input = serde_json::from_value::<ApiRequest>(json!({
        "req":"send_message", "session_id":id, "content":"hello",
        "images":[["image/png", "AQID"], ["video/mp4", "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy"]],
        "context":{"system":"ignored", "history":["ignored"], "worker_owns_loop":true}, "provider":"worker"
    })).unwrap();
    assert!(prepare_turn(&client.ctx, "anthropic", input.clone()).is_err());
    let (submitted, turn, directory) = prepare_turn(&client.ctx, "openai", input).unwrap();
    assert_eq!(submitted, id);
    assert_eq!(turn.prompt, "hello");
    assert_eq!(directory.as_deref(), Some(dir));
    assert_eq!(turn.provider, "openai");
    let ctx = turn.context.unwrap();
    assert!(ctx.system.is_none() && ctx.history.is_empty() && ctx.inference_binding.is_none());
    assert!(
        !ctx.worker_owns_loop && !ctx.worker_handles_tools && ctx.submitting_client_env.is_none()
    );
    assert!(ctx.allow_account_failover);
    assert_eq!(ctx.allow_model_fallback, Some(false));
    assert_eq!(
        ctx.route,
        Some(TurnRoute {
            model: "gpt-6".into(),
            api_method: None
        })
    );
    assert_eq!(ctx.reasoning_effort.as_deref(), Some("high"));
    let current = ctx.current_message.unwrap();
    assert_eq!(current["role"], "user");
    assert_eq!(current["content"][0]["type"], "image");
    assert_eq!(current["content"][1]["type"], "video");
    assert_eq!(current["content"][2]["text"], "hello");
    assert_eq!(
        select("anthropic:claude-sonnet-4-6").unwrap()["provider"],
        "anthropic"
    );
}

#[test]
fn message_validation_never_accepts_arbitrary_context_or_exposes_input() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    let id = client.create();
    let input = json!({"req":"send_message", "session_id":id, "content":"private"});
    for (field, value) in [
        ("system_reminder", json!("private")),
        ("no_reply", json!(true)),
        ("session_id", json!("session_other")),
        ("content", json!(" ")),
        ("images", json!([["image/svg+xml", "AQID"]])),
        ("images", json!([["image/jpeg", "not base64"]])),
        ("images", json!([["video/mp4", "AQID"]])),
    ] {
        let mut bad = input.clone();
        bad[field] = value;
        let err = prepare_turn(
            &client.ctx,
            "anthropic",
            serde_json::from_value(bad).unwrap(),
        )
        .unwrap_err();
        assert!(!format!("{err:#}").contains("private"));
    }
    let (_, turn, dir) = prepare_turn(
        &client.ctx,
        "anthropic",
        serde_json::from_value(input).unwrap(),
    )
    .unwrap();
    assert!(dir.is_none());
    assert_eq!(turn.context.unwrap().allow_model_fallback, Some(true));
}

#[test]
fn lease_registry_and_pending_dispatch_each_protect_clear_and_fork_is_independent() {
    let root = tempfile::tempdir().unwrap();
    let client = Client::new(root.path(), "a");
    client.save(OLD, prior("first"));
    let cp = |unfinished| {
        client.save(&format!("{OLD}.checkpoint"), json!({
        "tenant_id":"a", "session_id":OLD, "provider":"openai", "unfinished":unfinished, "prompt":"not part of history"
    }))
    };
    cp(false);
    let rename = client
        .request(json!({"req":"rename_session", "session_id":OLD, "title":"  custom  "}))
        .unwrap();
    assert_eq!(rename["provider"], "openai");
    assert_eq!(rename["event"]["display_title"], "custom");
    let fork = client.event(json!({"req":"fork_session", "session_id":OLD}));
    let child = &fork["session"]["session_id"];
    let clear = || client.request(json!({"req":"clear", "session_id":OLD}));
    let active = client.active.register("a", OLD, "").unwrap();
    assert!(clear().is_err());
    drop(active);
    let lease = handoff::Lease::acquire(&client.ctx, OLD).unwrap().unwrap();
    assert!(clear().is_err());
    drop(lease);
    cp(true);
    assert!(clear().is_err());
    cp(false);
    for command in [
        json!({"req":"compact", "session_id":OLD}),
        json!({"req":"runtime_command", "command":"usage", "session_id":OLD}),
    ] {
        let error = client.event(command);
        assert_eq!(error["ev"], "error");
        assert_eq!(error["code"], "unknown_request");
    }
    let history =
        |id| client.event(json!({"req":"get_history", "session_id":id}))["messages"].take();
    assert_eq!(history(OLD)[0]["content"], "first");
    assert_eq!(clear().unwrap()["event"]["ev"], "ok");
    assert_eq!(history(OLD), json!([]));
    assert_eq!(history(child.as_str().unwrap())[0]["content"], "first");
    let attached = client
        .request(json!({"req":"attach_session", "session_id":OLD}))
        .unwrap();
    assert_eq!(attached["provider"], "openai");
    assert_eq!(attached["event"]["session"]["title"], "custom");
    assert_eq!(
        client.event(json!({"req":"list_sessions"}))["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn linked_transcripts_and_metadata_cannot_import_foreign_tenant_data() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let a = Client::new(root.path(), "a");
    let b = Client::new(root.path(), "b");
    let id = b.create();
    a.create();
    a.save("session_unrelated", prior("local"));
    b.save(OLD, prior("foreign"));
    for path in [format!("sessions/{OLD}.json"), format!("mobile/{id}.json")] {
        symlink(
            b.ctx.store().resolve(&path).unwrap(),
            a.ctx.store().resolve(&path).unwrap(),
        )
        .unwrap();
    }
    for session in [OLD, &id] {
        let err = a
            .request(json!({"req":"get_history", "session_id":session}))
            .unwrap_err();
        assert_eq!(err.to_string(), "Cloud session storage unavailable");
    }
    assert_eq!(
        a.event(json!({"req":"list_sessions"}))["sessions"],
        json!([])
    );
}
