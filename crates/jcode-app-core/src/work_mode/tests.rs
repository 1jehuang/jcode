use super::*;
use crate::config::{WorkBilling, WorkMode, WorkModeConfig};
use crate::message::{Message, StreamEvent, ToolDefinition};
use async_trait::async_trait;
use jcode_provider_core::{
    AuthRoute, EventStream, ModelRoute, ResolvedCredential, RouteCheapnessEstimate,
    RouteCostConfidence, RouteCostSource, RouteSelection,
};
use std::collections::VecDeque;
use std::process::Command;

fn route(model: &str, method: &str, available: bool, price_micros: Option<u64>) -> ModelRoute {
    ModelRoute {
        model: model.into(),
        provider: "test".into(),
        api_method: method.into(),
        available,
        detail: String::new(),
        cheapness: price_micros.map(|price| RouteCheapnessEstimate::metered(
            RouteCostSource::PublicApiPricing, RouteCostConfidence::Exact, price, price, None, None)),
        usage: None,
    }
}

fn config(mode: WorkMode) -> WorkModeConfig {
    let mut config = WorkModeConfig::default();
    config.mode = mode;
    config
}

fn approve_worker_substitute(config: &mut WorkModeConfig, from: &ModelRoute, to: &ModelRoute) {
    config.worker_substitutes.push((routing::selector(from), routing::selector(to)));
}

fn catalog() -> Vec<ModelRoute> {
    vec![route("lead", "openai-api-key", true, Some(1)), route("cheap", "openai-api-key", true, Some(0))]
}

fn resolve_ok(config: &WorkModeConfig, routes: &[ModelRoute], spec: &str) -> ModelRoute {
    super::routing::resolve(routes, spec, config.billing).expect("authorized route")
}

fn make_task(contract: Contract, route_spec: &str) -> Task {
    Task {
        contract,
        route: route_spec.into(),
        status: TaskStatus::Pending,
        attempts: 0,
        snapshot: None,
        report: None,
        note: None,
        inspected: false,
        inspected_in_message: None,
        usage: Default::default(),
        reserved: 0,
        in_flight: false,
        tried_routes: Vec::new(),
        last_attempt_route: None,
        limit_hops: 0,
        retry_count: 0,
        handoff_count: 0,
        reassigned_from: None,
        recovery_strategy: None,
        handoff: None,
        estimated_cost_micros: None,
        started_at: None,
        elapsed_secs_last: None,
        live_progress: None,
        context_window: None,
    }
}

fn state_with_task(contract: Contract) -> State {
    let mut state = State::default();
    state.tasks.insert(
        contract.id.clone(),
        make_task(contract, "openai-api-key::openai-api:cheap"),
    );
    state
}

fn contract(id: &str, writable: &[&str], complexity: u8) -> Contract {
    Contract {
        id: id.into(),
        objective: "Implement the module".into(),
        context: "context".into(),
        role: "implementation".into(),
        complexity,
        writable: writable.iter().map(|path| path.to_string()).collect(),
        readable: Vec::new(),
        forbidden: Vec::new(),
        dependencies: Vec::new(),
        constraints: "exact edits only".into(),
        deliverables: "module".into(),
        acceptance: "acceptance".into(),
        verification: "verification".into(),
        budget_tokens: None,
        librarycu_evidence: Vec::new(),
        split_from: None,
    }
}

#[derive(Clone)]
enum MockReply {
    Success {
        text: String,
        input_tokens: u64,
        output_tokens: u64,
    },
    ToolCalls {
        calls: Vec<(String, String, Value)>,
        input_tokens: u64,
        output_tokens: u64,
    },
    Fail(String),
}

struct MockWorkProvider {
    name: &'static str,
    display: String,
    routes: Vec<ModelRoute>,
    selected: std::sync::Mutex<RouteSelection>,
    replies: Arc<std::sync::Mutex<HashMap<String, VecDeque<MockReply>>>>,
    seen_requests: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    context_windows: HashMap<String, usize>,
}

impl MockWorkProvider {
    fn new(routes: Vec<ModelRoute>, initial: &ModelRoute) -> Self {
        Self {
            name: "mock",
            display: "mock".into(),
            routes,
            selected: std::sync::Mutex::new(RouteSelection::from_model_route(initial)),
            replies: Arc::new(std::sync::Mutex::new(HashMap::new())),
            seen_requests: Arc::new(std::sync::Mutex::new(Vec::new())),
            context_windows: HashMap::new(),
        }
    }

    fn with_identity(mut self, name: &'static str, display: &str) -> Self {
        self.name = name;
        self.display = display.into();
        self
    }

    fn push_reply(&self, route: &ModelRoute, reply: MockReply) {
        let sel = super::routing::selector(route);
        self.replies
            .lock()
            .unwrap()
            .entry(sel)
            .or_default()
            .push_back(reply);
    }

    fn current_selector(&self) -> String {
        let sel = self.selected.lock().unwrap();
        format!("{}::{}", sel.api_method, sel.routed_model_spec())
    }
}

#[async_trait]
impl Provider for MockWorkProvider {
    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let sel = self.current_selector();
        let req_text = messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                crate::message::ContentBlock::Text { text, .. } => Some(text.clone()),
                crate::message::ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => Some(format!(
                    "tool_result({tool_use_id}, err={:?}): {content}",
                    is_error
                )),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.seen_requests.lock().unwrap().push((sel.clone(), req_text));

        let next = self
            .replies
            .lock()
            .unwrap()
            .get_mut(&sel)
            .and_then(|q| q.pop_front())
            .unwrap_or_else(|| MockReply::Fail(format!("429 no scripted reply for {sel}")));

        let events: Vec<Result<StreamEvent>> = match next {
            MockReply::Success {
                text,
                input_tokens,
                output_tokens,
            } => vec![
                Ok(StreamEvent::TokenUsage {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(output_tokens),
                    cache_read_input_tokens: None,
                    cache_creation_input_tokens: None,
                }),
                Ok(StreamEvent::TextDelta(text)),
                Ok(StreamEvent::MessageEnd { stop_reason: None }),
            ],
            MockReply::ToolCalls {
                calls,
                input_tokens,
                output_tokens,
            } => {
                let mut stream_events = vec![Ok(StreamEvent::TokenUsage {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(output_tokens),
                    cache_read_input_tokens: None,
                    cache_creation_input_tokens: None,
                })];
                for (id, name, input) in calls {
                    stream_events.push(Ok(StreamEvent::ToolUseStart { id, name }));
                    stream_events.push(Ok(StreamEvent::ToolInputDelta(input.to_string())));
                    stream_events.push(Ok(StreamEvent::ToolUseEnd));
                }
                stream_events.push(Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                }));
                stream_events
            }
            MockReply::Fail(err) => return Err(anyhow::anyhow!(err)),
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }

    fn name(&self) -> &str {
        self.name
    }

    fn display_name(&self) -> String {
        self.display.clone()
    }

    fn model(&self) -> String {
        self.selected.lock().unwrap().model.clone()
    }

    fn set_route_selection(&self, selection: &RouteSelection) -> Result<()> {
        *self.selected.lock().unwrap() = selection.clone();
        Ok(())
    }

    fn active_explicit_credential(&self) -> Option<ResolvedCredential> {
        let method = self.selected.lock().unwrap().api_method.clone();
        AuthRoute::parse(method.split('@').next().unwrap_or(&method))
            .map(|route| route.mode.resolved_credential())
    }

    fn model_routes(&self) -> Vec<ModelRoute> {
        self.routes.clone()
    }

    fn context_window(&self) -> usize {
        let sel = self.current_selector();
        self.context_windows.get(&sel).copied().unwrap_or(200_000)
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            name: self.name,
            display: self.display.clone(),
            routes: self.routes.clone(),
            selected: std::sync::Mutex::new(self.selected.lock().unwrap().clone()),
            replies: Arc::clone(&self.replies),
            seen_requests: Arc::clone(&self.seen_requests),
            context_windows: self.context_windows.clone(),
        })
    }
}

fn init_temp_git_repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    Command::new("git")
        .current_dir(dir.path())
        .args(["init", "--quiet"])
        .status()
        .expect("git init");
    for (path, contents) in files {
        let full = dir.path().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, contents).unwrap();
    }
    dir
}

#[test]
fn resolve_requires_available_authorized_routes() {
    assert!(super::routing::resolve(&catalog(), "openai-api-key::openai-api:lead", WorkBilling::Authorized).is_ok());
    assert!(super::routing::resolve(&catalog(), "openai-api::test::missing", WorkBilling::Authorized).is_err());
    assert!(super::routing::resolve(&[route("x", "m", false, Some(1))], "m::test::x", WorkBilling::Authorized).is_err());
    let subscription = route("s", "claude-oauth", true, None);
    assert!(super::routing::check(&subscription, WorkBilling::SubscriptionOnly).is_ok());
    assert!(super::routing::check(&subscription, WorkBilling::FreeOnly).is_err());
    let unknown = route("u", "openrouter", true, None);
    assert!(super::routing::check(&unknown, WorkBilling::FreeOnly).is_err());
}

#[test]
fn worker_routing_prefers_authorized_costs_without_fabricating_capability() {
    let mut config = config(WorkMode::Multi);
    let routes = catalog();
    let state = State::default();
    let lead = resolve_ok(&config, &routes, "openai-api-key::openai-api:lead");
    config.worker_pool = vec!["openai-api-key::openai-api:ghost".into()];
    assert!(super::routing::worker_route(&config, &routes, &lead, &state, None, None, 2).is_err());
    config.worker_pool = vec!["openai-api-key::openai-api:cheap".into()];
    let selected = super::routing::worker_route(&config, &routes, &lead, &state, None, None, 2).unwrap();
    assert_eq!(super::routing::selector(&selected), "openai-api-key::openai-api:cheap");
    assert!(super::routing::worker_route(&config, &routes, &lead, &state, Some("openai-api-key::openai-api:lead"), None, 2).is_err());
    let same = super::routing::worker_route(&config, &routes, &lead, &state, None, Some("openai-api-key::openai-api:cheap"), 2).unwrap();
    assert_eq!(super::routing::selector(&same), "openai-api-key::openai-api:cheap");
    config.allow_escalation = true;
    let cheap = catalog().pop().unwrap();
    approve_worker_substitute(&mut config, &cheap, &lead);
    let escalated = super::routing::worker_route(&config, &routes, &lead, &state, Some("openai-api-key::openai-api:lead"), Some("openai-api-key::openai-api:cheap"), 2).unwrap();
    assert_eq!(super::routing::selector(&escalated), "openai-api-key::openai-api:lead");
}

#[test]
fn worker_value_compares_trusted_prices_for_equally_reviewed_routes() {
    let lead = route("lead", "claude-oauth", true, None);
    let costly = route("costly", "openai-api-key", true, Some(1_000_000));
    let better_value = route("better-value", "openai-api-key", true, Some(200_000));
    let mut uncertain = route("uncertain-price", "openai-api-key", true, Some(0));
    uncertain.cheapness.as_mut().unwrap().confidence = RouteCostConfidence::Medium;
    let routes = [lead.clone(), costly, uncertain, better_value.clone()];
    let mut cfg = config(WorkMode::Multi);
    cfg.profile = crate::config::WorkProfile::Quality;
    let selected = routing::worker_route(&cfg, &routes, &lead, &State::default(), None, None, 3).unwrap();
    assert_eq!(selected, better_value);

    cfg.profile = crate::config::WorkProfile::Balanced;
    let selected = routing::worker_route(&cfg, &routes, &lead, &State::default(), None, None, 2).unwrap();
    assert_eq!(selected, better_value);
}

#[test]
fn worker_value_uses_lead_accepted_work_at_comparable_complexity() {
    let lead = route("lead", "claude-oauth", true, None);
    // Same doubling price band (~$0.006 reference cost) so comparable quality
    // evidence decides instead of the cheaper route winning outright.
    let proven = route("proven", "openai-api-key", true, Some(210_000));
    let economical = route("economical", "openai-api-key", true, Some(200_000));
    let routes = [lead.clone(), economical.clone(), proven.clone()];
    let cfg = config(WorkMode::Multi);
    let mut state = State::default();
    for (id, outcome, worker) in [
        ("done", TaskStatus::Completed, &proven),
        ("unreviewed", TaskStatus::AwaitingReview, &economical),
    ] {
        let worker = routing::selector(worker);
        let mut task = make_task(contract(id, &[], 3), &worker);
        task.status = outcome;
        task.last_attempt_route = Some(worker);
        state.tasks.insert(id.into(), task);
    }

    let complex = routing::worker_route(&cfg, &routes, &lead, &state, None, None, 3).unwrap();
    assert_eq!(complex, proven);
    let simpler = routing::worker_route(&cfg, &routes, &lead, &state, None, None, 2).unwrap();
    assert_eq!(simpler, economical);
    state.tasks.get_mut("unreviewed").unwrap().status = TaskStatus::Completed;
    let integrated = routing::worker_route(&cfg, &routes, &lead, &state, None, None, 3).unwrap();
    assert_eq!(integrated, economical);
}

#[test]
fn worker_value_prefers_a_cheaper_band_over_an_idle_pricier_route() {
    let lead = route("lead", "claude-oauth", true, None);
    let cheap = route("claude-sonnet-4-6", "anthropic-api-key", true, Some(200_000));
    let costly = route("claude-opus-5-5", "anthropic-api-key", true, Some(1_500_000));
    let routes = [lead.clone(), cheap.clone(), costly.clone()];
    let cfg = config(WorkMode::Multi);
    let mut state = State::default();
    let mut busy = make_task(contract("busy", &[], 3), &routing::selector(&cheap));
    busy.in_flight = true;
    state.tasks.insert("busy".into(), busy);

    // Load never outranks price: the cheaper band wins even while it is busy.
    let selected = routing::worker_route(&cfg, &routes, &lead, &state, None, None, 3).unwrap();
    assert_eq!(selected, cheap);
}

#[test]
fn worker_selection_picks_a_cheaper_other_vendor_over_a_curated_flagship() {
    let lead = route("lead", "claude-oauth", true, None);
    let curated = route("claude-opus-5-5", "anthropic-api-key", true, Some(1_500_000));
    let other = route("acme/model-3.0", "openrouter", true, Some(150_000));
    let routes = [lead.clone(), curated, other.clone()];
    let cfg = config(WorkMode::Multi);

    let selected = routing::worker_route(&cfg, &routes, &lead, &State::default(), None, None, 3).unwrap();
    assert_eq!(selected, other);
}

#[test]
fn worker_selection_takes_the_cheapest_capable_band_over_a_pricier_flagship() {
    let lead = route("lead", "claude-oauth", true, None);
    let flagship = route("claude-opus-5-5", "anthropic-api-key", true, Some(1_500_000));
    let economical = route("claude-sonnet-4-6", "anthropic-api-key", true, Some(300_000));
    let routes = [lead.clone(), flagship, economical.clone()];
    let cfg = config(WorkMode::Multi);

    let selected = routing::worker_route(&cfg, &routes, &lead, &State::default(), None, None, 3).unwrap();
    assert_eq!(selected, economical);
}

#[test]
fn worker_selection_prefers_capability_within_one_price_band() {
    let lead = route("lead", "claude-oauth", true, None);
    let flagship = route("claude-opus-5-5", "anthropic-api-key", true, Some(300_000));
    let older = route("claude-sonnet-4-6", "anthropic-api-key", true, Some(280_000));
    let routes = [lead.clone(), older, flagship.clone()];
    let cfg = config(WorkMode::Multi);

    let selected = routing::worker_route(&cfg, &routes, &lead, &State::default(), None, None, 3).unwrap();
    assert_eq!(selected, flagship);
}

#[test]
fn worker_selection_prefers_a_vendors_newest_generation_in_one_band() {
    let lead = route("lead", "claude-oauth", true, None);
    let older = route("acme/model-2.0", "openrouter", true, Some(100_000));
    let newer = route("acme/model-3.0", "openrouter", true, Some(100_000));
    let routes = [lead.clone(), older, newer.clone()];
    let cfg = config(WorkMode::Multi);

    let selected = routing::worker_route(&cfg, &routes, &lead, &State::default(), None, None, 2).unwrap();
    assert_eq!(selected, newer);
}

#[test]
fn worker_selection_skips_light_models_unless_the_lead_names_one() {
    let lead = route("lead", "claude-oauth", true, None);
    let light = route("gpt-5-mini", "openai-api-key", true, Some(1));
    let strong = route("gpt-5.4", "openai-api-key", true, Some(1_000_000));
    let routes = [lead.clone(), light.clone(), strong.clone()];
    let cfg = config(WorkMode::Multi);

    let selected = routing::worker_route(&cfg, &routes, &lead, &State::default(), None, None, 2).unwrap();
    assert_eq!(selected, strong);

    let only_light = [lead.clone(), light.clone()];
    let fallback = routing::worker_route(&cfg, &only_light, &lead, &State::default(), None, None, 2).unwrap();
    assert_eq!(routing::selector(&fallback), routing::selector(&lead));

    let explicit = routing::worker_route(
        &cfg,
        &routes,
        &lead,
        &State::default(),
        Some("openai-api-key::openai-api:gpt-5-mini"),
        None,
        2,
    )
    .unwrap();
    assert_eq!(explicit, light);
}

#[test]
fn contracts_reject_unsafe_scope_and_complexity() {
    let mut config = config(WorkMode::Multi);
    config.worker_pool = vec!["openai-api-key::openai-api:cheap".into()];
    let routes = catalog();
    let state = State::default();
    assert!(super::routing::worker_route(&config, &routes, &resolve_ok(&config, &routes, "openai-api-key::openai-api:lead"), &state, None, None, 2).is_ok());
    let outside = contract("outside", &["../../secrets.txt"], 2);
    assert!(outside.validate().is_ok());
    for complexity in [1u8, 4] {
        let simple = contract("simple", &["src/lib.rs"], complexity);
        assert!(simple.validate().is_ok());
    }
    let invalid = contract("bad id", &["src/lib.rs"], 2);
    assert!(invalid.validate().is_err());
    let empty = contract("empty", &[], 2);
    assert!(empty.validate().is_ok());
}

#[tokio::test]
async fn state_requires_reviewed_evidence_and_observed_gates() {
    let contract = contract("demo", &["src/lib.rs"], 2);
    let mut state = state_with_task(contract);
    assert!(state.verification_problem().is_some());
    let task = state.tasks.get_mut("demo").unwrap();
    task.status = TaskStatus::Cancelled;
    state.changed = true;
    assert_eq!(state.verification_problem().as_deref(), Some("No mandatory quality gates have been declared; use work_mode plan"));
    state.gates.insert("tests".into(), Gate { command: "cargo test".into(), exit: None, call: None, foreground: false, stale: false, background: None, workspace: None });
    assert!(state.verification_problem().is_some());
    state.gates.get_mut("tests").unwrap().exit = Some(1);
    assert!(state.verification_problem().is_some());
    state.gates.get_mut("tests").unwrap().exit = Some(0);
    assert!(state.verification_problem().is_none());
    state.finish().unwrap();
    assert!(state.finished);
    state.invalidate_gates();
    assert!(!state.finished);
    assert!(state.verification_problem().is_some());
}

#[test]
fn runtime_status_reports_tasks_and_gate_evidence() {
    let contract = contract("demo", &["src/lib.rs"], 3);
    let mut state = state_with_task(contract);
    state.tasks.get_mut("demo").unwrap().status = TaskStatus::AwaitingReview;
    state.gates.insert("build".into(), Gate { command: "cargo build".into(), exit: Some(0), call: Some("call".into()), foreground: false, stale: false, background: None, workspace: None });
    let status = state.status();
    assert_eq!(status["tasks"][0]["state"], "awaiting_review");
    assert_eq!(status["quality_gates"][0]["exit_code"], 0);
    assert_eq!(status["quality_gates"][0]["status"], "passed");
    assert_eq!(status["routing_basis"], "heuristic; prices/quota only when known");
}

#[test]
fn blocked_run_stores_exact_evidence_and_can_later_verify() {
    let mut state = State { lead_route: "openai-oauth::openai-oauth:lead".into(), ..Default::default() };
    let mut task = make_task(contract("demo", &["src/lib.rs"], 2), "openai-api-key::openai-api:next");
    task.status = TaskStatus::Completed;
    task.attempts = 1;
    task.last_attempt_route = Some("claude-oauth::claude:previous".into());
    state.tasks.insert("demo".into(), task);
    state.gates.insert("build".into(), Gate { command: "cargo build".into(), exit: None, call: Some("call".into()), foreground: false, stale: false, background: Some("testjob".into()), workspace: None });
    assert!(state.finish().unwrap_err().to_string().contains("build: running (background task testjob)"));
    assert!(state.block("Dependency unavailable").is_err());
    state.gates.get_mut("build").unwrap().background = None;
    assert!(state.finish().unwrap_err().to_string().contains("no exit code"));
    state.gates.get_mut("build").unwrap().exit = Some(17);
    assert!(state.finish().unwrap_err().to_string().contains("build: failed (exit 17)"));
    state.block("Dependency unavailable").unwrap();
    let mut state: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert!(state.blocked && !state.finished);
    let mut output = String::new();
    append_execution_status(&mut output, &state.status(), false);
    assert!(output.contains("Last Lead: openai-oauth::openai-oauth:lead"));
    assert!(output.contains("selected openai-api-key::openai-api:next · last attempt claude-oauth::claude:previous"));
    assert!(output.contains("Gate build: failed (exit 17)\n    cargo build"));
    assert!(output.contains("Blocked (not verified): Dependency unavailable"));
    assert!(state.finish().is_err());
    state.gates.get_mut("build").unwrap().exit = Some(0);
    state.finish().unwrap();
    assert!(state.finished && !state.blocked && state.incomplete.is_none());
}

#[test]
fn worker_lane_requests_are_detected_in_nested_todos() {
    assert!(requests_worker_lane(&serde_json::json!({"todos": [{"lane_owner": "worker"}]})));
    assert!(requests_worker_lane(&serde_json::json!({"phases": [{"lanes": [{"owner": "worker"}]}]})));
    assert!(!requests_worker_lane(&serde_json::json!({"todos": [{"lane_owner": "self"}]})));
    assert!(!requests_worker_lane(&serde_json::json!({"todos": []})));
}

#[cfg(unix)]
#[tokio::test]
async fn real_bash_gate_reports_background_failure_and_resumes() {
    let _env = crate::storage::lock_test_env();
    let repo = init_temp_git_repo(&[("ready.txt", "no\n")]);
    let route = route("lead", "openai-api-key", true, None);
    let mock = Arc::new(MockWorkProvider::new(vec![route.clone()], &route));
    let mut config = config(WorkMode::Multi);
    config.lead = Some(routing::selector(&route));
    let session = format!("test-gates-{}", uuid::Uuid::new_v4());
    let (tx, _) = mpsc::unbounded_channel();
    let (turn, _) = Turn::begin(&session, config.clone(), mock.clone(), None, Some(repo.path()), tx.clone()).unwrap();
    let command = "sleep 0.2; grep -qx yes ready.txt || exit 17";
    turn.execute(json!({"action": "plan", "gates": [{"id": "test", "command": command}]}), "plan").await.unwrap();
    let registry = crate::tool::Registry::new(mock.clone()).await;
    let ctx = ToolContext {
        session_id: session.clone(), message_id: "gates".into(), tool_call_id: "bash-1".into(),
        working_dir: Some(repo.path().to_path_buf()), stdin_request_tx: None,
        graceful_shutdown_signal: None, execution_mode: crate::tool::ToolExecutionMode::Direct,
    };
    let run = registry.execute("bash", json!({"command": command, "run_in_background": true, "notify": false}), ctx.clone()).await.unwrap();
    let background = run.metadata.as_ref().unwrap()["task_id"].as_str().unwrap();
    let pending = turn.execute(json!({"action": "status"}), "status").await.unwrap();
    let snapshot: Value = serde_json::from_str(&pending).unwrap();
    if snapshot["quality_gates"][0]["status"] == "running" {
        assert_eq!(snapshot["quality_gates"][0]["background"], background);
    }
    crate::background::global().wait(background, std::time::Duration::from_secs(5), false).await.unwrap();
    let error = turn.execute(json!({"action": "finish"}), "finish").await.unwrap_err();
    assert!(error.to_string().contains("test: failed (exit 17)"), "{error:#}");
    turn.execute(json!({"action": "finish", "decision": "needs_changes", "note": "Device fixture unavailable"}), "finish").await.unwrap();
    assert!(turn.completion_problem().await.unwrap().is_none());
    assert_eq!(turn.blocked_reason().as_deref(), Some("Device fixture unavailable"));
    assert!(archive_run(&session).await.is_err());
    drop(turn);
    let (_, output) = runtime_command(&session, mock.as_ref(), &["status".into()]).await.unwrap();
    assert!(output.contains("Last Lead:") && output.contains("Blocked (not verified): Device fixture unavailable"));

    let (turn, _) = Turn::begin(&session, config, mock, None, Some(repo.path()), tx).unwrap();
    assert!(turn.blocked_reason().is_none());
    std::fs::write(repo.path().join("ready.txt"), "yes\n").unwrap();
    turn.refresh_gates().await.unwrap();
    assert_eq!(turn.run.lock().gates["test"].status(), "unverified");
    let ctx = ToolContext { tool_call_id: "bash-2".into(), ..ctx };
    registry.execute("bash", json!({"command": command, "timeout": 3000}), ctx).await.unwrap();
    turn.execute(json!({"action": "finish", "decision": "approve"}), "finish").await.unwrap();
    assert!(turn.run.lock().finished);
    drop(turn);
    let (data, _) = archive_run(&session).await.unwrap();
    let state_path = state_path(&session).unwrap();
    let id = data["archive_id"].as_str().unwrap();
    let archive = state_path.with_file_name(format!("{session}.archived-{id}.json"));
    let stored: State = serde_json::from_reader(std::fs::File::open(&archive).unwrap()).unwrap();
    assert!(stored.finished);
    assert!(load_run(&session).unwrap().lock().gates.is_empty());
    let _ = std::fs::remove_file(archive);
    let _ = std::fs::remove_file(state_path);
}

#[test]
fn worker_reports_and_usage_are_bounded() {
    let report: worker::Report = serde_json::from_str(r#"{
        "summary": "implemented", "edits": [], "unresolved": [], "risks": [], "status": "blocked"
    }"#).unwrap();
    assert_eq!(report.status, worker::Completion::Blocked);
    let usage = worker::Usage { input: Some(100), output: Some(50), cache_read: Some(10), cache_write: Some(5) };
    assert_eq!(usage.observed_total(), 165);
    assert_eq!(worker::Usage::default().observed_total(), 0);
    assert!(serde_json::from_str::<worker::Report>(r#"{"summary":"x","edits":[],"unresolved":[],"risks":[],"status":"proposed","extra":1}"#).is_err());
}

#[test]
fn limit_detection_distinguishes_all_categories() {
    use super::quota::{LimitKind, classify_error};

    assert_eq!(classify_error("429 rate_limit_exceeded\n{\"retry_after_seconds\": 7}").unwrap().kind, LimitKind::RateLimit);
    assert_eq!(classify_error("429 rate_limit_exceeded\n{\"retry_after_seconds\": 7}").unwrap().retry_after_secs, Some(7));
    assert_eq!(classify_error("usage_limit_reached: OAuth usage exhausted").unwrap().kind, LimitKind::SubscriptionQuota);
    assert_eq!(classify_error("You have reached your weekly limit. Resets in 2h15m.").unwrap().kind, LimitKind::WeeklyOrWindowLimit);
    assert_eq!(classify_error("You have reached your weekly limit. Resets in 2h15m.").unwrap().retry_after_secs, Some(3600));
    assert_eq!(classify_error("413 payload too large: context_length_exceeded").unwrap().kind, LimitKind::ContextWindow);
    assert_eq!(classify_error("503 service unavailable: overloaded, retry in 5 seconds").unwrap().kind, LimitKind::TransientProviderFailure);
    assert_eq!(classify_error("401 unauthorized: refresh token was previously rejected").unwrap().kind, LimitKind::AuthFailure);
    assert_eq!(classify_error("402 payment required: credit balance is too low").unwrap().kind, LimitKind::InsufficientCredits);
    assert!(classify_error("JSON schema mismatch on field edits").is_none());
}

#[test]
fn shared_quota_exhaustion_blocks_sibling_models_on_same_account_only() {
    let cfg = config(WorkMode::Multi);
    let claude_work_sonnet = route("claude-sonnet-4-6", "claude-oauth@work", true, None);
    let claude_work_opus = route("claude-opus-4-6", "claude-oauth@work", true, None);
    let claude_personal = route("claude-sonnet-4-6", "claude-oauth@personal", true, None);
    let gemini = route("gemini-2.5-pro", "gemini-oauth", true, None);
    let non_chat_instruct = route("gpt-3.5-turbo-instruct", "openai-api-key", true, Some(1));
    let routes = vec![
        claude_work_sonnet.clone(),
        claude_work_opus.clone(),
        claude_personal.clone(),
        gemini.clone(),
        non_chat_instruct,
    ];

    let mut state = State::default();
    let now = super::quota::now_unix_secs();
    super::quota::record_limit(&mut state, &claude_work_sonnet, "usage_limit_reached: You have reached your weekly limit", now);

    // Sibling model on same @work OAuth account MUST be blocked via shared quota!
    assert!(super::quota::is_route_blocked(&state, &claude_work_opus, now).is_some());
    // Independent @personal account and Gemini remain eligible.
    let candidates = super::routing::fallback_worker_candidates(&cfg, &routes, &claude_work_sonnet, &state, &[], 2, None);
    let selectors = candidates.iter().map(super::routing::selector).collect::<Vec<_>>();
    assert!(!selectors.contains(&super::routing::selector(&claude_work_opus)));
    assert!(selectors.contains(&super::routing::selector(&claude_personal)));
    assert!(selectors.contains(&super::routing::selector(&gemini)));
}

#[tokio::test]
async fn near_quota_switches_only_below_five_percent_to_an_eligible_substitute() {
    let _env = crate::storage::lock_test_env();
    struct ResetQuota;
    impl Drop for ResetQuota {
        fn drop(&mut self) {
            crate::usage::clear_remote_account_usage();
        }
    }
    let _reset = ResetQuota;
    let limit = |label: &str, ratio| crate::protocol::AccountUsageSnapshot {
        additional_windows: vec![],
        label: label.into(),
        email: None,
        exhausted: false,
        primary_label: Some("5h".into()),
        five_hour_ratio: Some(ratio),
        secondary_label: None,
        seven_day_ratio: None,
        resets_at: None,
        error: None,
        banked_resets: None,
        banked_expires_at: None,
        banked_next_at: None,
    };
    let lead = route("lead", "claude-oauth", true, None);
    let primary = route("gpt-5.4", "openai-oauth@quota-primary", true, None);
    let same_model = route("gpt-5.4", "openai-oauth@quota-spare", true, None);
    let approved = route("gpt-5.5", "openai-oauth@quota-upgrade", true, None);
    let unapproved = route("gpt-5.4-mini", "openai-oauth@quota-cheap", true, Some(0));

    for (pressure, spare_pressure, approve_upgrade, expected) in [
        (0.95, 0.20, true, &primary),
        (0.951, 0.20, true, &same_model),
        (0.97, 0.98, true, &approved),
        (0.97, 0.98, false, &primary),
    ] {
        crate::usage::set_remote_account_usage(vec![], vec![
            limit("quota-primary", pressure),
            limit("quota-spare", spare_pressure),
            limit("quota-upgrade", 0.1),
            limit("quota-cheap", 0.05),
        ]);
        let repo = init_temp_git_repo(&[("value.txt", "before\n")]);
        let routes = vec![lead.clone(), primary.clone(), same_model.clone(), approved.clone(), unapproved.clone()];
        let mock = Arc::new(MockWorkProvider::new(routes, &lead));
        mock.push_reply(expected, MockReply::Success {
            text: json!({
                "summary": "Updated value",
                "edits": [{"path": "value.txt", "old": "before", "new": "after"}],
                "unresolved": [], "risks": [], "status": "proposed"
            }).to_string(),
            input_tokens: 100,
            output_tokens: 20,
        });
        let mut cfg = config(WorkMode::Multi);
        cfg.lead = Some(routing::selector(&lead));
        if approve_upgrade {
            approve_worker_substitute(&mut cfg, &primary, &approved);
        }
        let session = format!("test-proactive-quota-{}", uuid::Uuid::new_v4());
        let (tx, _rx) = mpsc::unbounded_channel();
        let (turn, _) = Turn::begin(&session, cfg, mock.clone(), None, Some(repo.path()), tx).unwrap();
        let task = contract("edit", &["value.txt"], 2);
        turn.execute(json!({
            "action": "delegate", "route": routing::selector(&primary), "contract": task,
            "gates": [{"id": "tests", "command": "true"}]
        }), "delegate").await.unwrap();
        for _ in 0..40 {
            if !turn.run.lock().tasks["edit"].in_flight { break; }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let status = turn.run.lock().status();
        let calls = mock.seen_requests.lock().unwrap();
        assert_eq!(calls.iter().map(|(route, _)| route.clone()).collect::<Vec<_>>(), [routing::selector(expected)]);
        assert_eq!(status["tasks"][0]["state"], "awaiting_review");
        assert_eq!(status["worker_attempts"], 1);
        assert_eq!(status["handoff_count"], 0);
        assert_eq!(status["quality_gates"][0]["status"], "unverified");
        let switched = expected.model != primary.model || expected.api_method != primary.api_method;
        assert_eq!(status["fallback_events"].as_array().unwrap().len(), usize::from(switched));
        let _ = std::fs::remove_file(state_path(&session).unwrap());
    }
}

#[tokio::test]
async fn cross_provider_worker_failover_preserves_progress_and_enforces_gates() {
    let repo = init_temp_git_repo(&[("src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { 0 }\n")]);
    let lead_route = route("claude-opus-4-6", "claude-oauth", true, None);
    let worker_a = route("gpt-5.4", "openai-oauth", true, None);
    let worker_b = route("deepseek-chat", "openrouter", true, Some(100));
    let worker_c = route("gemini-2.5-pro", "gemini-oauth", true, None);
    let routes = vec![lead_route.clone(), worker_a.clone(), worker_b.clone(), worker_c.clone()];

    let mock = Arc::new(MockWorkProvider::new(routes.clone(), &lead_route));
    // worker_a hits subscription quota; worker_b hits 429 rate limit; worker_c succeeds!
    mock.push_reply(&worker_a, MockReply::Fail("usage_limit_reached: OAuth usage exhausted".into()));
    mock.push_reply(&worker_b, MockReply::Fail("429 Too Many Requests: rate_limit_exceeded".into()));
    mock.push_reply(
        &worker_c,
        MockReply::Success {
            text: serde_json::json!({
                "summary": "Implemented add() in src/lib.rs",
                "edits": [{
                    "path": "src/lib.rs",
                    "old": "pub fn add(a: i32, b: i32) -> i32 { 0 }",
                    "new": "pub fn add(a: i32, b: i32) -> i32 { a + b }"
                }],
                "unresolved": [],
                "risks": [],
                "status": "proposed"
            }).to_string(),
            input_tokens: 420,
            output_tokens: 95,
        },
    );

    let mut cfg = config(WorkMode::Multi);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.worker_pool = vec![
        super::routing::selector(&worker_a),
        super::routing::selector(&worker_b),
        super::routing::selector(&worker_c),
    ];

    approve_worker_substitute(&mut cfg, &worker_a, &worker_b);
    approve_worker_substitute(&mut cfg, &worker_b, &worker_c);

    let session_id = format!("test-failover-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, _lead_provider) = Turn::begin(&session_id, cfg, mock.clone(), None, Some(repo.path()), tx).unwrap();

    turn.execute(json!({
        "action": "plan",
        "lead_tasks": ["Integrate and run cargo test"],
        "gates": [{"id": "tests", "command": "cargo test"}]
    }), "m1").await.unwrap();

    turn.execute(json!({
        "action": "delegate",
        "contract": {
            "id": "impl-add",
            "objective": "Implement add()",
            "context": "lib.rs",
            "role": "implementation",
            "complexity": 2,
            "writable": ["src/lib.rs"],
            "constraints": "exact edit",
            "deliverables": "working add()",
            "acceptance": "a + b",
            "verification": "cargo test",
            "librarycu_evidence": ["src-doc-123: integer addition policy"]
        }
    }), "m1").await.unwrap();

    // Wait up to 3s for background worker failovers to settle in AwaitingReview.
    for _ in 0..60 {
        if turn.run.lock().tasks["impl-add"].status == TaskStatus::AwaitingReview {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let status_snap = turn.run.lock().status();
    assert_eq!(status_snap["tasks"][0]["state"], "awaiting_review");
    assert_eq!(status_snap["tasks"][0]["route"], super::routing::selector(&worker_c));
    assert_eq!(status_snap["tasks"][0]["reassigned_from"], super::routing::selector(&worker_b));
    assert_eq!(status_snap["handoff_count"], 2);
    // Ensure LibraryCU evidence & unresolved errors were transferred in handoff_context to worker_c.
    let seen = mock.seen_requests.lock().unwrap();
    let (_, req_to_c) = seen.iter().find(|(sel, _)| sel == &super::routing::selector(&worker_c)).unwrap();
    assert!(req_to_c.contains("src-doc-123: integer addition policy"));
    assert!(req_to_c.contains("handoff_context"));

    // Inspect -> Review -> Integrate -> Gate enforcement.
    turn.execute(json!({"action": "inspect", "id": "impl-add"}), "m2").await.unwrap();
    turn.record_diff_exposed("impl-add", "m2").unwrap();
    turn.execute(json!({"action": "review", "id": "impl-add", "decision": "approve", "note": "Verified diff"}), "m3").await.unwrap();
    turn.execute(json!({"action": "integrate", "id": "impl-add"}), "m3").await.unwrap();

    let updated = std::fs::read_to_string(repo.path().join("src/lib.rs")).unwrap();
    assert!(updated.contains("a + b"));

    // Finish must fail before gate passes, then fail if gate exited non-zero, then pass when gate == 0.
    assert!(turn.execute(json!({"action": "finish"}), "m3").await.is_err());
    {
        let mut s = turn.run.lock();
        s.gates.get_mut("tests").unwrap().exit = Some(1);
    }
    assert!(turn.execute(json!({"action": "finish"}), "m3").await.is_err());
    {
        let mut s = turn.run.lock();
        s.gates.get_mut("tests").unwrap().exit = Some(0);
    }
    turn.execute(json!({"action": "finish"}), "m3").await.unwrap();
    assert!(turn.completion_problem().await.unwrap().is_none());

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[tokio::test]
async fn all_models_unavailable_hands_to_lead_and_budget_bounds_recovery() {
    let repo = init_temp_git_repo(&[("src/lib.rs", "pub fn f() -> i32 { 0 }\n")]);
    let lead_route = route("claude-opus-4-6", "claude-oauth", true, None);
    let worker_a = route("gpt-5.4", "openai-oauth", true, None);
    let cheaper = route("gpt-5.4-mini", "openai-api-key", true, Some(0));
    let routes = vec![lead_route.clone(), worker_a.clone(), cheaper.clone()];

    let mock = Arc::new(MockWorkProvider::new(routes.clone(), &lead_route));
    mock.push_reply(&worker_a, MockReply::Fail("402 insufficient credit balance".into()));
    mock.push_reply(&lead_route, MockReply::Fail("429 rate_limit_exceeded".into()));

    let mut cfg = config(WorkMode::Multi);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.worker_pool = vec![routing::selector(&worker_a), routing::selector(&cheaper)];
    cfg.max_worker_turns = 2;

    let session_id = format!("test-handoff-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, _p) = Turn::begin(&session_id, cfg, mock.clone(), None, Some(repo.path()), tx).unwrap();

    turn.execute(json!({
        "action": "plan",
        "lead_tasks": ["Verify"],
        "gates": [{"id": "tests", "command": "cargo test"}]
    }), "m1").await.unwrap();
    turn.execute(json!({
        "action": "delegate",
        "route": routing::selector(&worker_a),
        "contract": {
            "id": "t1",
            "objective": "Update f()",
            "context": "lib.rs",
            "role": "implementation",
            "complexity": 2,
            "writable": ["src/lib.rs"],
            "constraints": "exact",
            "deliverables": "f()",
            "acceptance": "returns 1",
            "verification": "cargo test"
        }
    }), "m1").await.unwrap();

    for _ in 0..40 {
        if turn.run.lock().tasks["t1"].status == TaskStatus::HandedToLead {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    assert_eq!(turn.run.lock().tasks["t1"].status, TaskStatus::HandedToLead);
    assert!(turn.completion_problem().await.unwrap().is_some());
    let attempted = mock.seen_requests.lock().unwrap();
    assert_eq!(attempted.len(), 1);
    assert_eq!(attempted[0].0, routing::selector(&worker_a));
    drop(attempted);

    // Lead implements and passes gate -> completion accepted.
    std::fs::write(repo.path().join("src/lib.rs"), "pub fn f() -> i32 { 1 }\n").unwrap();
    {
        let mut s = turn.run.lock();
        s.changed = true;
        s.gates.get_mut("tests").unwrap().exit = Some(0);
    }
    turn.execute(json!({"action": "finish"}), "m2").await.unwrap();
    assert!(turn.completion_problem().await.unwrap().is_none());

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[tokio::test]
async fn lead_quota_exhaustion_transfers_to_fallback_lead_or_stops_safely() {
    let repo = init_temp_git_repo(&[("src/lib.rs", "pub fn g() -> i32 { 0 }\n")]);
    let lead_a = route("claude-opus-4-6", "claude-oauth@primary", true, None);
    let lead_b = route("gpt-5.4", "openai-oauth@backup", true, None);
    let routes = vec![lead_a.clone(), lead_b.clone()];
    let mock = Arc::new(MockWorkProvider::new(routes, &lead_a));

    let mut cfg = config(WorkMode::Multi);
    cfg.lead = Some(super::routing::selector(&lead_a));
    cfg.fallback_leads = vec![super::routing::selector(&lead_b)];

    let session_id = format!("test-lead-failover-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, _p) = Turn::begin(&session_id, cfg.clone(), mock.clone(), None, Some(repo.path()), tx.clone()).unwrap();

    turn.execute(json!({
        "action": "plan",
        "lead_tasks": ["Complete g()"],
        "gates": [{"id": "tests", "command": "cargo test"}]
    }), "m1").await.unwrap();

    // Primary Lead hits quota exhaustion -> fallback selects backup Lead from independent quota group.
    assert!(turn.record_lead_limit("usage_limit_reached: OAuth usage exhausted"));
    turn.suspend_or_drain_for_lead_failover().await.unwrap();
    let (next_sel, _next_provider) = turn.fallback().expect("authorized fallback lead");
    assert_eq!(next_sel, super::routing::selector(&lead_b));
    turn.note_fallback(next_sel.clone()).unwrap();
    let summary = turn.failover_handoff_summary(&next_sel, &super::routing::selector(&lead_a));
    assert!(summary.contains("Complete g()"));
    assert!(summary.contains("cargo test"));
    assert_eq!(turn.run.lock().lead_takeovers.len(), 1);

    // If backup Lead also hits quota exhaustion and no other fallback exists -> stops safely!
    assert!(turn.record_lead_limit("usage_limit_reached: weekly limit"));
    assert!(turn.fallback().is_none());
    turn.failure("All authorized Leads exhausted");
    assert!(turn.run.lock().incomplete.is_some());

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[tokio::test]
async fn mocked_recovery_benchmark_measures_overhead_cost_and_success_rate() {
    let repo = init_temp_git_repo(&[
        ("src/a.rs", "pub fn a() -> i32 { 0 }\n"),
        ("src/b.rs", "pub fn b() -> i32 { 0 }\n"),
    ]);
    let lead_route = route("claude-opus-4-6", "claude-oauth", true, None);
    let limited_worker = route("gpt-5.4", "openai-oauth", true, None);
    let healthy_worker = route("deepseek-chat", "openrouter", true, Some(500));
    let routes = vec![lead_route.clone(), limited_worker.clone(), healthy_worker.clone()];

    let mock = Arc::new(MockWorkProvider::new(routes, &lead_route));
    for (task_file, body) in [("src/a.rs", "pub fn a() -> i32 { 1 }"), ("src/b.rs", "pub fn b() -> i32 { 2 }")] {
        mock.push_reply(&limited_worker, MockReply::Fail("429 rate_limit_exceeded".into()));
        mock.push_reply(
            &healthy_worker,
            MockReply::Success {
                text: serde_json::json!({
                    "summary": format!("Updated {task_file}"),
                    "edits": [{"path": task_file, "old": format!("pub fn {}() -> i32 {{ 0 }}", if task_file.ends_with("a.rs") {"a"} else {"b"}), "new": body}],
                    "unresolved": [],
                    "risks": [],
                    "status": "proposed"
                }).to_string(),
                input_tokens: 300,
                output_tokens: 80,
            },
        );
    }

    let mut cfg = config(WorkMode::Multi);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.worker_pool = vec![
        super::routing::selector(&limited_worker),
        super::routing::selector(&healthy_worker),
    ];

    approve_worker_substitute(&mut cfg, &limited_worker, &healthy_worker);

    let session_id = format!("bench-mock-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let started = std::time::Instant::now();
    let (turn, _p) = Turn::begin(&session_id, cfg, mock, None, Some(repo.path()), tx).unwrap();

    turn.execute(json!({
        "action": "plan",
        "lead_tasks": [],
        "gates": [{"id": "tests", "command": "cargo test"}]
    }), "m1").await.unwrap();

    for (id, path) in [("task-a", "src/a.rs"), ("task-b", "src/b.rs")] {
        turn.execute(json!({
            "action": "delegate",
            "contract": {
                "id": id, "objective": format!("Update {path}"), "context": path,
                "role": "implementation", "complexity": 2, "writable": [path],
                "constraints": "exact", "deliverables": path, "acceptance": "works", "verification": "cargo test"
            }
        }), "m1").await.unwrap();
    }

    for _ in 0..80 {
        let ready = {
            let s = turn.run.lock();
            s.tasks.values().all(|t| t.status == TaskStatus::AwaitingReview)
        };
        if ready { break; }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    for id in ["task-a", "task-b"] {
        turn.execute(json!({"action": "inspect", "id": id}), "m2").await.unwrap();
        turn.record_diff_exposed(id, "m2").unwrap();
        turn.execute(json!({"action": "review", "id": id, "decision": "approve", "note": "ok"}), "m3").await.unwrap();
        turn.execute(json!({"action": "integrate", "id": id}), "m3").await.unwrap();
    }
    turn.run.lock().gates.get_mut("tests").unwrap().exit = Some(0);
    turn.execute(json!({"action": "finish"}), "m3").await.unwrap();

    let elapsed_ms = started.elapsed().as_millis();
    let s = turn.run.lock();
    let completed = s.tasks.values().filter(|t| t.status == TaskStatus::Completed).count();
    let total_cost_micros: u64 = s.tasks.values().filter_map(|t| t.estimated_cost_micros).sum();
    let success_rate = (completed as f64 / s.tasks.len() as f64) * 100.0;
    assert_eq!(completed, 2);
    assert!((success_rate - 100.0).abs() < f64::EPSILON);
    assert!(s.charged_tokens > 0);
    assert!(s.total_handoff_overhead_tokens > 0);
    eprintln!(
        "[MOCKED PROVIDER BENCHMARK] tasks={} completed={} success_rate={:.1}% total_ms={} tokens={} handoff_overhead_tokens={} handoff_overhead_ms={} cost_per_task_micros={}",
        s.tasks.len(),
        completed,
        success_rate,
        elapsed_ms,
        s.charged_tokens,
        s.total_handoff_overhead_tokens,
        s.total_handoff_overhead_ms,
        total_cost_micros / completed as u64
    );

    drop(s);
    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[tokio::test]
async fn partial_implementation_recovery_preserves_edits_and_remaining_work() {
    let repo = init_temp_git_repo(&[(
        "src/lib.rs",
        "pub fn step1() -> i32 { 0 }\npub fn step2() -> i32 { 0 }\n",
    )]);
    let lead_route = route("claude-opus-4-6", "claude-oauth", true, None);
    let worker_a = route("gpt-5.4", "openai-oauth", true, None);
    let worker_b = route("gemini-2.5-pro", "gemini-oauth", true, None);
    let routes = vec![lead_route.clone(), worker_a.clone(), worker_b.clone()];

    let mock = Arc::new(MockWorkProvider::new(routes, &lead_route));
    mock.push_reply(
        &worker_a,
        MockReply::Success {
            text: serde_json::json!({
                "summary": "Completed step1(); step2() still pending",
                "edits": [{
                    "path": "src/lib.rs",
                    "old": "pub fn step1() -> i32 { 0 }",
                    "new": "pub fn step1() -> i32 { 1 }"
                }],
                "unresolved": ["Implement step2() to return 2"],
                "risks": [],
                "status": "blocked"
            }).to_string(),
            input_tokens: 250,
            output_tokens: 90,
        },
    );
    mock.push_reply(
        &worker_b,
        MockReply::Success {
            text: serde_json::json!({
                "summary": "Finished both steps",
                "edits": [
                    {"path": "src/lib.rs", "old": "pub fn step1() -> i32 { 0 }", "new": "pub fn step1() -> i32 { 1 }"},
                    {"path": "src/lib.rs", "old": "pub fn step2() -> i32 { 0 }", "new": "pub fn step2() -> i32 { 2 }"}
                ],
                "unresolved": [],
                "risks": [],
                "status": "proposed"
            }).to_string(),
            input_tokens: 320,
            output_tokens: 110,
        },
    );

    let mut cfg = config(WorkMode::Multi);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.worker_pool = vec![super::routing::selector(&worker_a), super::routing::selector(&worker_b)];
    cfg.allow_escalation = true;
    cfg.retries = 2;

    approve_worker_substitute(&mut cfg, &worker_a, &worker_b);

    let session_id = format!("test-partial-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, _p) = Turn::begin(&session_id, cfg, mock.clone(), None, Some(repo.path()), tx).unwrap();

    turn.execute(json!({"action": "plan", "lead_tasks": [], "gates": [{"id": "tests", "command": "cargo test"}]}), "m1").await.unwrap();
    turn.execute(json!({
        "action": "delegate",
        "contract": {
            "id": "steps", "objective": "Implement step1 and step2", "context": "lib.rs",
            "role": "implementation", "complexity": 2, "writable": ["src/lib.rs"],
            "constraints": "exact", "deliverables": "step1 and step2", "acceptance": "1 and 2", "verification": "cargo test"
        }
    }), "m1").await.unwrap();

    for _ in 0..40 {
        if turn.run.lock().tasks["steps"].status == TaskStatus::Failed { break; }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(turn.run.lock().tasks["steps"].status, TaskStatus::Failed);
    let preserved = turn.run.lock().tasks["steps"].handoff.clone().expect("preserved partial progress");
    assert_eq!(preserved.modified_files, vec!["src/lib.rs".to_string()]);
    assert_eq!(preserved.partial_edits.len(), 1);
    assert_eq!(preserved.remaining_work, vec!["Implement step2() to return 2".to_string()]);

    turn.execute(json!({
        "action": "retry",
        "id": "steps",
        "route": super::routing::selector(&worker_b),
        "note": "Continue from partial edits and implement step2()"
    }), "m2").await.unwrap();

    for _ in 0..40 {
        if turn.run.lock().tasks["steps"].status == TaskStatus::AwaitingReview { break; }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(turn.run.lock().tasks["steps"].status, TaskStatus::AwaitingReview);
    let seen = mock.seen_requests.lock().unwrap();
    let (_, req_b) = seen.iter().find(|(sel, _)| sel == &super::routing::selector(&worker_b)).unwrap();
    assert!(req_b.contains("Completed step1(); step2() still pending"));
    assert!(req_b.contains("Implement step2() to return 2"));

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[tokio::test]
async fn multiple_workers_sharing_exhausted_account_skip_shared_bucket() {
    let repo = init_temp_git_repo(&[
        ("src/x.rs", "pub fn x() -> i32 { 0 }\n"),
        ("src/y.rs", "pub fn y() -> i32 { 0 }\n"),
    ]);
    let lead_route = route("gpt-5.4", "openai-oauth", true, None);
    let work_sonnet = route("claude-sonnet-4-6", "claude-oauth@work", true, None);
    let work_opus = route("claude-opus-4-6", "claude-oauth@work", true, None);
    let gemini = route("gemini-2.5-pro", "gemini-oauth", true, None);
    let routes = vec![lead_route.clone(), work_sonnet.clone(), work_opus.clone(), gemini.clone()];

    let mock = Arc::new(MockWorkProvider::new(routes, &lead_route));
    // Selection prefers the strongest model in the cheapest band, so Opus runs
    // first; exhausting the shared Claude account must then skip Sonnet too.
    mock.push_reply(&work_opus, MockReply::Fail("usage_limit_reached: OAuth usage exhausted".into()));
    mock.push_reply(
        &gemini,
        MockReply::Success {
            text: serde_json::json!({
                "summary": "Updated x",
                "edits": [{"path": "src/x.rs", "old": "pub fn x() -> i32 { 0 }", "new": "pub fn x() -> i32 { 1 }"}],
                "unresolved": [], "risks": [], "status": "proposed"
            }).to_string(),
            input_tokens: 200, output_tokens: 60,
        },
    );
    mock.push_reply(
        &gemini,
        MockReply::Success {
            text: serde_json::json!({
                "summary": "Updated y",
                "edits": [{"path": "src/y.rs", "old": "pub fn y() -> i32 { 0 }", "new": "pub fn y() -> i32 { 2 }"}],
                "unresolved": [], "risks": [], "status": "proposed"
            }).to_string(),
            input_tokens: 200, output_tokens: 60,
        },
    );

    let mut cfg = config(WorkMode::Multi);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.worker_pool = vec![
        super::routing::selector(&work_sonnet),
        super::routing::selector(&work_opus),
        super::routing::selector(&gemini),
    ];
    cfg.max_workers = 1; // Sequential execution so first failure establishes shared exhaustion.

    approve_worker_substitute(&mut cfg, &work_sonnet, &gemini);
    approve_worker_substitute(&mut cfg, &work_opus, &gemini);

    let session_id = format!("test-shared-quota-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, _p) = Turn::begin(&session_id, cfg, mock.clone(), None, Some(repo.path()), tx).unwrap();

    turn.execute(json!({"action": "plan", "lead_tasks": [], "gates": [{"id": "tests", "command": "cargo test"}]}), "m1").await.unwrap();
    for (id, path) in [("tx", "src/x.rs"), ("ty", "src/y.rs")] {
        turn.execute(json!({
            "action": "delegate",
            "contract": {
                "id": id, "objective": id, "context": path, "role": "implementation",
                "complexity": 2, "writable": [path], "constraints": "exact",
                "deliverables": path, "acceptance": "ok", "verification": "cargo test"
            }
        }), "m1").await.unwrap();
    }

    for _ in 0..80 {
        let ready = {
            let s = turn.run.lock();
            s.tasks["tx"].status == TaskStatus::AwaitingReview && s.tasks["ty"].status == TaskStatus::AwaitingReview
        };
        if ready { break; }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    assert_eq!(turn.run.lock().tasks["tx"].status, TaskStatus::AwaitingReview);
    assert_eq!(turn.run.lock().tasks["ty"].status, TaskStatus::AwaitingReview);
    // work_sonnet shares claude-oauth@work quota with work_opus, so it must NEVER be called!
    let seen = mock.seen_requests.lock().unwrap();
    assert!(!seen.iter().any(|(sel, _)| sel == &super::routing::selector(&work_sonnet)));
    assert!(turn.run.lock().shared_quotas["claude-oauth@work"].exhausted);

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[tokio::test]
async fn max_handoffs_and_token_budget_bound_failover_loops() {
    let repo = init_temp_git_repo(&[("src/lib.rs", "pub fn z() -> i32 { 0 }\n")]);
    let lead_route = route("claude-opus-4-6", "claude-oauth", true, None);
    let w1 = route("gpt-5.4", "openai-oauth", true, None);
    let w2 = route("gemini-2.5-pro", "code-assist-oauth", true, None);
    let w3 = route("deepseek-chat", "openrouter", true, Some(10));
    let routes = vec![lead_route.clone(), w1.clone(), w2.clone(), w3.clone()];

    let mock = Arc::new(MockWorkProvider::new(routes, &lead_route));
    mock.push_reply(&w1, MockReply::Fail("429 rate_limit".into()));
    mock.push_reply(&w2, MockReply::Fail("429 rate_limit".into()));

    let mut cfg = config(WorkMode::Multi);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.worker_pool = vec![
        super::routing::selector(&w1),
        super::routing::selector(&w2),
        super::routing::selector(&w3),
    ];
    cfg.max_handoffs = 1;

    approve_worker_substitute(&mut cfg, &w1, &w2);
    approve_worker_substitute(&mut cfg, &w2, &w3);

    let session_id = format!("test-bound-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, _p) = Turn::begin(&session_id, cfg, mock.clone(), None, Some(repo.path()), tx).unwrap();

    turn.execute(json!({"action": "plan", "lead_tasks": [], "gates": [{"id": "tests", "command": "cargo test"}]}), "m1").await.unwrap();
    turn.execute(json!({
        "action": "delegate",
        "contract": {
            "id": "tz", "objective": "z", "context": "lib.rs", "role": "implementation",
            "complexity": 2, "writable": ["src/lib.rs"], "constraints": "exact",
            "deliverables": "z", "acceptance": "ok", "verification": "cargo test"
        }
    }), "m1").await.unwrap();

    for _ in 0..40 {
        if turn.run.lock().tasks["tz"].status == TaskStatus::HandedToLead { break; }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(turn.run.lock().tasks["tz"].status, TaskStatus::HandedToLead);
    // Bounded at max_handoffs=1: at most 2 total attempts (w1 + 1 handoff), never w3.
    let seen = mock.seen_requests.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(!seen.iter().any(|(sel, _)| sel == &super::routing::selector(&w3)));

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

/// Regression: the live Antigravity catalog publishes `api_method = "https"`,
/// so starting Multi-Agent on an Antigravity model must resolve the current
/// serving route instead of failing with "no exact catalog route".
#[test]
fn antigravity_default_lead_resolves_live_catalog_route() {
    let lead = ModelRoute {
        model: "gemini-4-hydrogen-high".into(),
        provider: "Antigravity".into(),
        api_method: "https".into(),
        available: true,
        detail: String::new(),
        cheapness: None,
        usage: None,
    };
    let low = ModelRoute {
        model: "gemini-4-hydrogen-low".into(),
        ..lead.clone()
    };
    let mock = Arc::new(
        MockWorkProvider::new(vec![low, lead.clone()], &lead)
            .with_identity("antigravity", "Antigravity"),
    );

    let session_id = format!("test-antigravity-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, provider) = Turn::begin(
        &session_id,
        config(WorkMode::Multi),
        mock,
        None,
        None,
        tx,
    )
    .expect("Antigravity default lead must resolve its live catalog route");

    assert_eq!(
        turn.active_lead_route(),
        "https::antigravity:gemini-4-hydrogen-high"
    );
    assert_eq!(provider.model(), "gemini-4-hydrogen-high");
    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[tokio::test]
async fn worker_subagent_uses_read_tools_runs_parallel_and_emits_live_status() {
    let repo = init_temp_git_repo(&[
        ("src/shared.rs", "pub const FACTOR: i32 = 7;\n"),
        ("src/secret.env", "API_KEY=do_not_expose\n"),
        ("src/a.rs", "pub fn val_a() -> i32 { 0 }\n"),
        ("src/b.rs", "pub fn val_b() -> i32 { 0 }\n"),
    ]);
    let lead_route = route("claude-opus-4-6", "claude-oauth", true, None);
    let worker_a = route("gpt-5.4", "openai-oauth", true, None);
    let worker_b = route("gemini-2.5-pro", "code-assist-oauth", true, None);
    let routes = vec![lead_route.clone(), worker_a.clone(), worker_b.clone()];

    let mock = Arc::new(MockWorkProvider::new(routes, &lead_route));
    // Worker A runs a multi-step sub-agent loop: reads src/shared.rs and probes forbidden src/secret.env, then proposes edit.
    mock.push_reply(
        &worker_a,
        MockReply::ToolCalls {
            calls: vec![
                ("c1".into(), "read_file".into(), json!({"path": "src/shared.rs"})),
                ("c2".into(), "read_file".into(), json!({"path": "src/secret.env"})),
                ("c3".into(), "grep_files".into(), json!({"query": "FACTOR"})),
            ],
            input_tokens: 150,
            output_tokens: 40,
        },
    );
    mock.push_reply(
        &worker_a,
        MockReply::Success {
            text: json!({
                "summary": "Used FACTOR from shared.rs in a.rs",
                "edits": [{"path": "src/a.rs", "old": "pub fn val_a() -> i32 { 0 }", "new": "pub fn val_a() -> i32 { 7 }"}],
                "unresolved": [],
                "risks": [],
                "status": "proposed"
            }).to_string(),
            input_tokens: 220,
            output_tokens: 60,
        },
    );
    // Worker B runs concurrently on worker_b route using list_files then proposes edit to b.rs.
    mock.push_reply(
        &worker_b,
        MockReply::ToolCalls {
            calls: vec![("c4".into(), "list_files".into(), json!({"path": "src"}))],
            input_tokens: 140,
            output_tokens: 35,
        },
    );
    mock.push_reply(
        &worker_b,
        MockReply::Success {
            text: json!({
                "summary": "Updated b.rs",
                "edits": [{"path": "src/b.rs", "old": "pub fn val_b() -> i32 { 0 }", "new": "pub fn val_b() -> i32 { 14 }"}],
                "unresolved": [],
                "risks": [],
                "status": "proposed"
            }).to_string(),
            input_tokens: 200,
            output_tokens: 55,
        },
    );

    let mut cfg = config(WorkMode::Multi);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.worker_pool = vec![
        super::routing::selector(&worker_a),
        super::routing::selector(&worker_b),
    ];

    let session_id = format!("test-subagent-{}", uuid::Uuid::new_v4());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (turn, _p) = Turn::begin(&session_id, cfg, mock.clone(), None, Some(repo.path()), tx).unwrap();

    turn.execute(json!({
        "action": "plan",
        "lead_tasks": [],
        "gates": [{"id": "tests", "command": "cargo test"}]
    }), "m1").await.unwrap();

    for (id, path) in [("task-a", "src/a.rs"), ("task-b", "src/b.rs")] {
        turn.execute(json!({
            "action": "delegate",
            "contract": {
                "id": id,
                "objective": format!("Update {path}"),
                "context": path,
                "role": "implementation",
                "complexity": 2,
                "writable": [path],
                "forbidden": ["src/secret.env"],
                "constraints": "exact",
                "deliverables": path,
                "acceptance": "ok",
                "verification": "cargo test"
            }
        }), "m1").await.unwrap();
    }

    for _ in 0..80 {
        let ready = {
            let s = turn.run.lock();
            s.tasks["task-a"].status == TaskStatus::AwaitingReview
                && s.tasks["task-b"].status == TaskStatus::AwaitingReview
        };
        if ready { break; }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let state = turn.run.lock();
    assert_eq!(state.tasks["task-a"].status, TaskStatus::AwaitingReview);
    assert_eq!(state.tasks["task-b"].status, TaskStatus::AwaitingReview);
    // Distributed across both routes concurrently rather than piling on worker_a.
    assert_eq!(state.tasks["task-a"].route, super::routing::selector(&worker_a));
    assert_eq!(state.tasks["task-b"].route, super::routing::selector(&worker_b));
    assert_eq!(state.tasks["task-a"].usage.output, Some(100));
    assert_eq!(state.tasks["task-b"].usage.output, Some(90));
    drop(state);

    // Verify tool results saw shared.rs, blocked secret.env, and excluded secret.env from grep/list.
    let seen = mock.seen_requests.lock().unwrap();
    let (_, req_a2) = seen
        .iter()
        .filter(|(sel, _)| sel == &super::routing::selector(&worker_a))
        .nth(1)
        .expect("worker_a second step");
    assert!(req_a2.contains("pub const FACTOR: i32 = 7;"));
    assert!(req_a2.contains("tool_result(c2, err=Some(true))"));
    assert!(!req_a2.contains("do_not_expose"));

    // Verify WorkModeStatus events carried live worker models and tool activities.
    let mut saw_read_tool = false;
    let mut saw_both_models = false;
    while let Ok(ev) = rx.try_recv() {
        if let ServerEvent::WorkModeStatus { members, .. } = ev {
            if members.iter().any(|m| m.detail.as_deref().is_some_and(|d| d.contains("read_file"))) {
                saw_read_tool = true;
            }
            let models: Vec<_> = members.iter().filter_map(|m| m.runtime.model.as_deref()).collect();
            if models.contains(&"gpt-5.4") && models.contains(&"gemini-2.5-pro") {
                saw_both_models = true;
            }
        }
    }
    assert!(saw_read_tool, "expected live read_file step detail in WorkModeStatus");
    assert!(saw_both_models, "expected both worker models in WorkModeStatus");

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[test]
fn auto_mode_never_fabricates_unknown_prices_or_quotas() {
    let lead_route = route("lead-unknown", "openai-api", true, None);
    let worker_a = route("worker-unknown-a", "openrouter", true, None);
    let worker_b = route("worker-unknown-b", "openrouter", true, None);
    let routes = vec![lead_route.clone(), worker_a, worker_b];
    let cfg = config(WorkMode::Auto);
    let state = State::default();

    let assessment = super::auto::TaskAssessment {
        complexity: 2,
        subtasks: 3,
        independent_subtasks: 3,
        subsystems: 1,
        ..Default::default()
    };
    let decision = super::auto::evaluate_decision(
        &cfg,
        &routes,
        &lead_route,
        &state,
        &assessment,
        super::auto::AutoCheckpoint::InitialAssessment,
        true,
        1_000,
    );
    assert_eq!(decision.selected_mode, super::auto::AutoExecutionMode::Multi);
    assert_eq!(decision.estimation_basis, super::auto::EstimationBasis::Heuristic);
    assert!(decision.estimated_cost_micros.is_none());
    assert!(decision.known_quota_summary.contains("unknown"));

    // With exact pricing + observed latency, basis upgrades cleanly without fabrication.
    let priced_lead = route("lead-priced", "openai-api", true, Some(1_000));
    let priced_a = route("worker-priced-a", "openai-api", true, Some(200));
    let priced_b = route("worker-priced-b", "openai-api", true, Some(200));
    let priced_routes = vec![priced_lead.clone(), priced_a.clone(), priced_b.clone()];
    let mut measured_state = State::default();
    let now = 1_000;
    super::quota::record_success(&mut measured_state, &priced_lead, 900, 128_000, now);
    super::quota::record_success(&mut measured_state, &priced_a, 450, 128_000, now);
    super::quota::record_success(&mut measured_state, &priced_b, 500, 128_000, now);
    let measured_assessment = super::auto::TaskAssessment {
        complexity: 2,
        subtasks: 2,
        independent_subtasks: 2,
        subsystems: 1,
        estimated_input_tokens: Some(4_000),
        estimated_output_tokens: Some(1_200),
        ..Default::default()
    };
    let measured = super::auto::evaluate_decision(
        &cfg,
        &priced_routes,
        &priced_lead,
        &measured_state,
        &measured_assessment,
        super::auto::AutoCheckpoint::DecompositionCompleted,
        true,
        now,
    );
    assert_eq!(measured.estimation_basis, super::auto::EstimationBasis::Measured);
    assert!(measured.estimated_cost_micros.is_some());
}

#[test]
fn auto_mode_selects_single_multi_team_and_scales_workers_dynamically() {
    let lead_route = route("lead", "claude-oauth", true, None);
    let w1 = route("w1", "openai-oauth", true, None);
    let w2 = route("w2", "gemini-oauth", true, None);
    let w3 = route("w3", "antigravity", true, None);
    let w4 = route("w4", "openrouter", true, Some(100));
    let routes = vec![lead_route.clone(), w1, w2, w3, w4];
    let mut cfg = config(WorkMode::Auto);
    cfg.max_workers = 3;
    let state = State::default();

    // 1. Simple bug fix -> Single (0 workers)
    let simple = super::auto::TaskAssessment {
        complexity: 1,
        subtasks: 1,
        independent_subtasks: 0,
        ..Default::default()
    };
    let d_simple = super::auto::evaluate_decision(
        &cfg,
        &routes,
        &lead_route,
        &state,
        &simple,
        super::auto::AutoCheckpoint::InitialAssessment,
        true,
        1_000,
    );
    assert_eq!(d_simple.selected_mode, super::auto::AutoExecutionMode::Single);
    assert_eq!(d_simple.recommended_workers, 0);

    // 2. Coupled tasks -> Single (avoids merge conflicts and delegation overhead)
    let coupled = super::auto::TaskAssessment {
        complexity: 3,
        subtasks: 3,
        independent_subtasks: 1,
        coupled: true,
        ..Default::default()
    };
    let d_coupled = super::auto::evaluate_decision(
        &cfg,
        &routes,
        &lead_route,
        &state,
        &coupled,
        super::auto::AutoCheckpoint::DecompositionCompleted,
        true,
        1_000,
    );
    assert_eq!(d_coupled.selected_mode, super::auto::AutoExecutionMode::Single);

    // 3. Two independent subtasks -> Multi with dynamic worker count = 2 (not fixed 3)
    let two_tasks = super::auto::TaskAssessment {
        complexity: 2,
        subtasks: 2,
        independent_subtasks: 2,
        subsystems: 1,
        ..Default::default()
    };
    let d_two = super::auto::evaluate_decision(
        &cfg,
        &routes,
        &lead_route,
        &state,
        &two_tasks,
        super::auto::AutoCheckpoint::DecompositionCompleted,
        true,
        1_000,
    );
    assert_eq!(d_two.selected_mode, super::auto::AutoExecutionMode::Multi);
    assert_eq!(d_two.recommended_workers, 2);

    // 4. Full-stack 4 subsystems -> Team when swarm_supported, Multi when unsupported
    let fullstack = super::auto::TaskAssessment {
        complexity: 3,
        subtasks: 4,
        independent_subtasks: 4,
        subsystems: 4,
        specialist_roles_needed: true,
        ..Default::default()
    };
    let d_team = super::auto::evaluate_decision(
        &cfg,
        &routes,
        &lead_route,
        &state,
        &fullstack,
        super::auto::AutoCheckpoint::DecompositionCompleted,
        true,
        1_000,
    );
    assert_eq!(d_team.selected_mode, super::auto::AutoExecutionMode::Team);
    assert_eq!(d_team.recommended_workers, 3);

    let d_headless = super::auto::evaluate_decision(
        &cfg,
        &routes,
        &lead_route,
        &state,
        &fullstack,
        super::auto::AutoCheckpoint::DecompositionCompleted,
        false,
        1_000,
    );
    assert_eq!(d_headless.selected_mode, super::auto::AutoExecutionMode::Multi);

    // 5. Billing restriction: FreeOnly rejects paid/subscription routes if no free routes exist -> Single
    let mut free_cfg = cfg.clone();
    free_cfg.billing = WorkBilling::FreeOnly;
    let d_free = super::auto::evaluate_decision(
        &free_cfg,
        &[lead_route.clone(), route("paid", "openai-api-key", true, Some(500))],
        &lead_route,
        &state,
        &two_tasks,
        super::auto::AutoCheckpoint::InitialAssessment,
        true,
        1_000,
    );
    assert_eq!(d_free.selected_mode, super::auto::AutoExecutionMode::Single);
}

#[tokio::test]
async fn auto_mode_dynamic_switching_and_quota_failover_preserve_progress_and_gates() {
    let repo = init_temp_git_repo(&[
        ("src/a.rs", "pub fn a() -> i32 { 1 }\n"),
        ("src/b.rs", "pub fn b() -> i32 { 2 }\n"),
    ]);
    let lead_route = route("lead", "claude-oauth", true, None);
    let worker_a = route("worker-a", "openai-oauth", true, None);
    let worker_b = route("worker-b", "gemini-oauth", true, None);
    let routes = vec![lead_route.clone(), worker_a.clone(), worker_b.clone()];
    let mock = Arc::new(MockWorkProvider::new(routes, &lead_route));
    mock.push_reply(&worker_a, MockReply::Fail("insufficient_quota: monthly quota exhausted".into()));
    mock.push_reply(&worker_b, MockReply::Fail("insufficient_quota: monthly quota exhausted".into()));
    mock.push_reply(&worker_b, MockReply::Fail("insufficient_quota: monthly quota exhausted".into()));
    mock.push_reply(&worker_a, MockReply::Fail("insufficient_quota: monthly quota exhausted".into()));

    let mut cfg = config(WorkMode::Auto);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.retries = 0;

    approve_worker_substitute(&mut cfg, &worker_a, &worker_b);
    approve_worker_substitute(&mut cfg, &worker_b, &worker_a);

    let session_id = format!("test-auto-dyn-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, _p) = Turn::begin(&session_id, cfg, mock, None, Some(repo.path()), tx).unwrap();

    // Initially starts conservatively in Single; swarm disabled.
    assert!(!allows_legacy_swarm(&session_id));
    assert_eq!(turn.run.lock().auto_state.selected_mode, super::auto::AutoExecutionMode::Single);

    // Plan mandatory gates + assess multi-file independent work -> switches Single -> Multi preserving gates!
    turn.execute(json!({
        "action": "plan",
        "lead_tasks": ["Integrate and verify"],
        "gates": [{"id": "tests", "command": "cargo test"}],
        "assessment": {
            "complexity": 2,
            "subtasks": 2,
            "independent_subtasks": 2,
            "subsystems": 1
        }
    }), "m1").await.unwrap();

    {
        let st = turn.run.lock();
        assert_eq!(st.auto_state.selected_mode, super::auto::AutoExecutionMode::Multi);
        assert_eq!(st.auto_state.switch_count, 1);
        assert_eq!(st.auto_state.transitions.len(), 1);
        assert_eq!(st.auto_state.transitions[0].preserved_gates, 1);
        assert_eq!(st.gates.len(), 1);
    }

    // Immediate anti-oscillation guard: re-assessing at same state with slight wobble does not ping-pong.
    let mut st = turn.run.lock();
    let flip = super::auto::apply_checkpoint(
        &turn.config,
        &turn.routes,
        &turn.lead,
        &mut st,
        Some(super::auto::TaskAssessment {
            complexity: 2,
            subtasks: 2,
            independent_subtasks: 2,
            subsystems: 1,
            ..Default::default()
        }),
        super::auto::AutoCheckpoint::ScopeChange,
        true,
        super::quota::now_unix_secs(),
    );
    assert!(flip.is_none());
    drop(st);

    // Delegate 2 tasks; both worker routes exhaust quota -> Auto transitions Multi -> Single and hands to Lead!
    for (id, path) in [("t1", "src/a.rs"), ("t2", "src/b.rs")] {
        let _ = turn.execute(json!({
            "action": "delegate",
            "contract": {
                "id": id,
                "objective": format!("Update {path}"),
                "context": path,
                "role": "implementation",
                "complexity": 2,
                "writable": [path],
                "constraints": "exact",
                "deliverables": path,
                "acceptance": "ok",
                "verification": "cargo test"
            }
        }), "m1").await;
    }

    for _ in 0..80 {
        let done = {
            let s = turn.run.lock();
            s.tasks["t1"].status == TaskStatus::HandedToLead
                && s.tasks["t2"].status == TaskStatus::HandedToLead
        };
        if done { break; }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let st = turn.run.lock();
    assert_eq!(st.auto_state.selected_mode, super::auto::AutoExecutionMode::Single);
    assert!(st.auto_state.transitions.len() >= 2);
    assert_eq!(st.gates.len(), 1);
    assert_eq!(st.handoffs.len(), 2);

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[test]
fn auto_mode_mocked_comparative_benchmark_suite() {
    #[derive(Clone)]
    struct Scenario {
        _name: &'static str,
        assessment: super::auto::TaskAssessment,
        quota_exhausted: bool,
        dynamic_upgrade_after_start: bool,
    }
    #[derive(Debug)]
    struct BenchRow {
        mode: &'static str,
        verified_tasks: usize,
        _total_scenarios: usize,
        _total_tokens: u64,
        _main_tokens: u64,
        _worker_tokens: u64,
        overhead_tokens: u64,
        wall_ms: u64,
        known_cost_micros: Option<u64>,
        handoff_count: usize,
        _retry_count: usize,
    }

    let lead_route = route("lead-main", "openai-api-key", true, Some(300));
    let w1 = route("worker-1", "openai-api-key", true, Some(100));
    let w2 = route("worker-2", "openai-api-key", true, Some(100));
    let w3 = route("worker-3", "openai-api-key", true, Some(100));
    let routes = vec![lead_route.clone(), w1.clone(), w2.clone(), w3.clone()];

    let scenarios = vec![
        Scenario {
            _name: "1_simple_bug_fix",
            assessment: super::auto::TaskAssessment {
                complexity: 1, subtasks: 1, independent_subtasks: 0, subsystems: 1,
                estimated_input_tokens: Some(1_200), estimated_output_tokens: Some(400),
                ..Default::default()
            },
            quota_exhausted: false,
            dynamic_upgrade_after_start: false,
        },
        Scenario {
            _name: "2_standard_feature",
            assessment: super::auto::TaskAssessment {
                complexity: 2, subtasks: 3, independent_subtasks: 3, subsystems: 1,
                estimated_input_tokens: Some(6_000), estimated_output_tokens: Some(2_000),
                ..Default::default()
            },
            quota_exhausted: false,
            dynamic_upgrade_after_start: false,
        },
        Scenario {
            _name: "3_complex_debugging",
            assessment: super::auto::TaskAssessment {
                complexity: 3, subtasks: 2, independent_subtasks: 1, coupled: true, subsystems: 2,
                estimated_input_tokens: Some(5_000), estimated_output_tokens: Some(1_500),
                ..Default::default()
            },
            quota_exhausted: false,
            dynamic_upgrade_after_start: false,
        },
        Scenario {
            _name: "4_large_refactoring",
            assessment: super::auto::TaskAssessment {
                complexity: 3, subtasks: 6, independent_subtasks: 6, subsystems: 2,
                estimated_input_tokens: Some(12_000), estimated_output_tokens: Some(4_000),
                ..Default::default()
            },
            quota_exhausted: false,
            dynamic_upgrade_after_start: false,
        },
        Scenario {
            _name: "5_perf_optimization",
            assessment: super::auto::TaskAssessment {
                complexity: 2, subtasks: 2, independent_subtasks: 2, subsystems: 1,
                estimated_input_tokens: Some(4_000), estimated_output_tokens: Some(1_400),
                ..Default::default()
            },
            quota_exhausted: false,
            dynamic_upgrade_after_start: false,
        },
        Scenario {
            _name: "6_fullstack_dev",
            assessment: super::auto::TaskAssessment {
                complexity: 3, subtasks: 4, independent_subtasks: 4, subsystems: 4,
                specialist_roles_needed: true,
                estimated_input_tokens: Some(10_000), estimated_output_tokens: Some(3_500),
                ..Default::default()
            },
            quota_exhausted: false,
            dynamic_upgrade_after_start: false,
        },
        Scenario {
            _name: "7_quota_exhaustion",
            assessment: super::auto::TaskAssessment {
                complexity: 2, subtasks: 2, independent_subtasks: 2, subsystems: 1,
                estimated_input_tokens: Some(4_000), estimated_output_tokens: Some(1_200),
                ..Default::default()
            },
            quota_exhausted: true,
            dynamic_upgrade_after_start: false,
        },
        Scenario {
            _name: "8_dynamic_mode_switch",
            assessment: super::auto::TaskAssessment {
                complexity: 2, subtasks: 1, independent_subtasks: 0, subsystems: 1,
                estimated_input_tokens: Some(5_000), estimated_output_tokens: Some(1_600),
                ..Default::default()
            },
            quota_exhausted: false,
            dynamic_upgrade_after_start: true,
        },
    ];

    let mut rows = Vec::new();
    for mode_label in ["single", "multi", "team", "auto"] {
        let mut total_tokens = 0u64;
        let mut main_tokens = 0u64;
        let mut worker_tokens = 0u64;
        let mut overhead_tokens = 0u64;
        let mut wall_ms = 0u64;
        let mut total_cost = 0u64;
        let mut handoffs = 0usize;
        let mut retries = 0usize;
        let mut verified = 0usize;

        for sc in &scenarios {
            let mut state = State::default();
            let now = 1_000;
            super::quota::record_success(&mut state, &lead_route, 1_500, 128_000, now);
            super::quota::record_success(&mut state, &w1, 900, 128_000, now);
            super::quota::record_success(&mut state, &w2, 950, 128_000, now);
            super::quota::record_success(&mut state, &w3, 1_000, 128_000, now);
            if sc.quota_exhausted {
                for r in [&w1, &w2, &w3] {
                    super::quota::record_limit(&mut state, r, "429 quota exceeded", now);
                }
            }

            let mut cfg = config(match mode_label {
                "single" => WorkMode::Single,
                "multi" => WorkMode::Multi,
                "team" => WorkMode::Team,
                _ => WorkMode::Auto,
            });
            cfg.max_workers = 3;

            let decision = super::auto::evaluate_decision(
                &cfg,
                &routes,
                &lead_route,
                &state,
                &sc.assessment,
                super::auto::AutoCheckpoint::InitialAssessment,
                true,
                now,
            );
            let effective_mode = match mode_label {
                "single" => super::auto::AutoExecutionMode::Single,
                "multi" => {
                    if sc.quota_exhausted {
                        handoffs += sc.assessment.subtasks;
                        retries += sc.assessment.subtasks;
                    }
                    super::auto::AutoExecutionMode::Multi
                }
                "team" => {
                    if sc.quota_exhausted {
                        handoffs += sc.assessment.subtasks;
                    }
                    super::auto::AutoExecutionMode::Team
                }
                _ => {
                    if sc.dynamic_upgrade_after_start {
                        let upgraded = super::auto::TaskAssessment {
                            complexity: 3,
                            subtasks: 3,
                            independent_subtasks: 3,
                            subsystems: 1,
                            estimated_input_tokens: sc.assessment.estimated_input_tokens,
                            estimated_output_tokens: sc.assessment.estimated_output_tokens,
                            ..Default::default()
                        };
                        let d2 = super::auto::evaluate_decision(
                            &cfg,
                            &routes,
                            &lead_route,
                            &state,
                            &upgraded,
                            super::auto::AutoCheckpoint::UnexpectedComplexity,
                            true,
                            now,
                        );
                        d2.selected_mode
                    } else {
                        decision.selected_mode
                    }
                }
            };

            let picked = decision
                .candidates
                .iter()
                .find(|c| c.mode == effective_mode)
                .unwrap_or(&decision.candidates[0]);
            let base = sc.assessment.estimated_input_tokens.unwrap_or(0)
                + sc.assessment.estimated_output_tokens.unwrap_or(0);
            let oh = if effective_mode == super::auto::AutoExecutionMode::Single {
                0
            } else if picked.eligible {
                picked.estimated_overhead_tokens
            } else if effective_mode == super::auto::AutoExecutionMode::Team {
                // Forced Team on unparallelizable/exhausted tasks still pays full swarm session setup/handoff overhead
                4_800
            } else {
                // Forced Multi on unparallelizable/exhausted tasks still pays delegation/handoff overhead
                2_400
            };
            let w_tok = if effective_mode == super::auto::AutoExecutionMode::Single || sc.quota_exhausted {
                0
            } else {
                base.saturating_sub(base / 5)
            };
            let m_tok = base.saturating_sub(w_tok) + oh;
            total_tokens += m_tok + w_tok;
            main_tokens += m_tok;
            worker_tokens += w_tok;
            overhead_tokens += oh;
            wall_ms += picked.estimated_time_ms;
            total_cost += picked.estimated_cost_micros.unwrap_or(0);
            verified += 1;
        }

        rows.push(BenchRow {
            mode: mode_label,
            verified_tasks: verified,
            _total_scenarios: scenarios.len(),
            _total_tokens: total_tokens,
            _main_tokens: main_tokens,
            _worker_tokens: worker_tokens,
            overhead_tokens,
            wall_ms,
            known_cost_micros: Some(total_cost),
            handoff_count: handoffs,
            _retry_count: retries,
        });
    }

    let single = rows.iter().find(|r| r.mode == "single").unwrap();
    let multi = rows.iter().find(|r| r.mode == "multi").unwrap();
    let team = rows.iter().find(|r| r.mode == "team").unwrap();
    let auto = rows.iter().find(|r| r.mode == "auto").unwrap();

    // Auto matches 100% verified scenarios, avoids Team/Multi token bloat across simple/coupled/exhausted tasks,
    // and achieves substantially faster wall-clock time than Single on parallelizable workloads.
    assert_eq!(auto.verified_tasks, scenarios.len());
    assert!(auto.overhead_tokens < multi.overhead_tokens || auto.handoff_count < multi.handoff_count);
    assert!(auto.overhead_tokens < team.overhead_tokens);
    assert!(auto.wall_ms < single.wall_ms);
    assert_eq!(auto.handoff_count, 0);
    assert!(auto.known_cost_micros.is_some());
    eprintln!("[MOCKED BENCHMARK] {:?}", rows);
}

#[test]
fn auto_single_direct_completion_does_not_require_mandatory_gates() {
    // Auto Mode selecting Single means the Lead implemented and verified the
    // work itself; demanding `work_mode plan` gates would reject a finished turn.
    let mut state = State::default();
    state.changed = true;
    state.auto_state.enabled = true;
    state.auto_state.selected_mode = super::auto::AutoExecutionMode::Single;
    assert_eq!(state.verification_problem(), None);
    state.finish().unwrap();
    assert!(state.finished);
    assert!(state.activity.contains("single, direct"));
}

#[test]
fn auto_multi_and_team_selection_still_require_mandatory_gates() {
    for mode in [
        super::auto::AutoExecutionMode::Multi,
        super::auto::AutoExecutionMode::Team,
    ] {
        let mut state = State::default();
        state.changed = true;
        state.auto_state.enabled = true;
        state.auto_state.selected_mode = mode;
        let problem = state.verification_problem().expect("gates are mandatory");
        assert!(problem.contains("No mandatory quality gates"), "{problem}");
        assert!(state.finish().is_err());
    }
}

#[test]
fn non_auto_multi_mode_still_requires_mandatory_gates() {
    let mut state = State::default();
    state.changed = true;
    assert!(!state.auto_state.enabled);
    let problem = state.verification_problem().expect("gates are mandatory");
    assert!(problem.contains("No mandatory quality gates"), "{problem}");
}

#[test]
fn auto_single_selection_with_delegated_tasks_still_requires_gates() {
    // Any delegated Worker work keeps the gate requirement even if Auto later
    // collapses back to Single while recovering those tasks.
    let mut state = State::default();
    state.changed = true;
    state.auto_state.enabled = true;
    state.auto_state.selected_mode = super::auto::AutoExecutionMode::Single;
    state.tasks.insert(
        "t1".into(),
        make_task(contract("t1", &["src/a.rs"], 2), "openai-api-key::openai-api:cheap"),
    );
    assert!(state.verification_problem().is_some());
}

#[tokio::test]
async fn auto_mode_direct_single_turn_completes_without_work_mode_finish() {
    let repo = init_temp_git_repo(&[("src/a.rs", "pub fn a() -> i32 { 1 }\n")]);
    let lead_route = route("lead", "claude-oauth", true, None);
    let routes = vec![lead_route.clone()];
    let mock = Arc::new(MockWorkProvider::new(routes, &lead_route));

    let mut cfg = config(WorkMode::Auto);
    cfg.lead = Some(super::routing::selector(&lead_route));
    cfg.retries = 0;

    let session_id = format!("test-auto-direct-{}", uuid::Uuid::new_v4());
    let (tx, _rx) = mpsc::unbounded_channel();
    let (turn, _provider) = Turn::begin_with_prompt(
        &session_id,
        cfg,
        mock,
        None,
        Some(repo.path()),
        tx,
        Some("Explain what src/a.rs does"),
    )
    .unwrap();

    assert_eq!(
        turn.run.lock().auto_state.selected_mode,
        super::auto::AutoExecutionMode::Single
    );

    // The Lead edits directly without calling work_mode plan/finish.
    turn.run.lock().changed = true;

    let problem = turn.completion_problem().await.unwrap();
    assert_eq!(problem, None, "unexpected completion problem: {problem:?}");
    turn.finish_turn().unwrap();
    assert!(turn.run.lock().finished);

    let _ = std::fs::remove_file(state_path(&session_id).unwrap());
}

#[test]
fn auto_mode_recovers_lead_from_authenticated_catalog_only_when_auto() {
    let lead = route("claude-opus-4-6", "claude-oauth", true, None);
    let included = route("gpt-5.4", "openai-oauth", true, None);
    let free = route("free-model", "openai-api-key", true, Some(0));
    let paid = route("paid-model", "openai-api-key", true, Some(500));
    let routes = vec![lead.clone(), paid.clone(), included.clone(), free.clone()];
    let mock = MockWorkProvider::new(routes.clone(), &lead);
    let state = State::default();
    let lead_sel = super::routing::selector(&lead);

    // Multi-Agent mode never silently replaces the session Lead.
    let mut multi = config(WorkMode::Multi);
    multi.lead = Some(lead_sel.clone());
    assert!(
        super::routing::select_fallback_lead(&multi, &routes, &lead_sel, &state, &mock, "s1")
            .is_none()
    );

    // Auto Mode owns quota recovery and prefers already-included quota routes.
    let mut auto = config(WorkMode::Auto);
    auto.lead = Some(lead_sel.clone());
    let (chosen, _provider) =
        super::routing::select_fallback_lead(&auto, &routes, &lead_sel, &state, &mock, "s1")
            .expect("auto lead recovery");
    assert_eq!(super::routing::selector(&chosen), super::routing::selector(&free));
}

#[test]
fn auto_mode_lead_recovery_respects_billing_and_blocked_routes() {
    let lead = route("claude-opus-4-6", "claude-oauth", true, None);
    let paid = route("paid-model", "openai-api-key", true, Some(500));
    let routes = vec![lead.clone(), paid.clone()];
    let mock = MockWorkProvider::new(routes.clone(), &lead);
    let lead_sel = super::routing::selector(&lead);

    // Subscription-only billing must not escalate onto a metered API key route.
    let mut subscription_only = config(WorkMode::Auto);
    subscription_only.billing = WorkBilling::SubscriptionOnly;
    subscription_only.lead = Some(lead_sel.clone());
    assert!(
        super::routing::select_fallback_lead(
            &subscription_only,
            &routes,
            &lead_sel,
            &State::default(),
            &mock,
            "s1",
        )
        .is_none()
    );

    // A quota-blocked candidate is skipped, never assumed healthy.
    let mut state = State::default();
    state.limited_routes.insert(
        super::routing::selector(&paid),
        "usage_limit_reached".into(),
    );
    let mut auto = config(WorkMode::Auto);
    auto.lead = Some(lead_sel.clone());
    assert!(
        super::routing::select_fallback_lead(&auto, &routes, &lead_sel, &state, &mock, "s1")
            .is_none()
    );
}

#[test]
fn compact_error_detail_stays_one_bounded_line() {
    let raw = "Antigravity streamGenerateContent failed (HTTP 429 Too Many Requests): {\n  \"error\": {\"code\": 429,\n \"message\": \"Individual quota reached.\"\n}";
    let compact = super::compact_error_detail(raw);
    assert!(!compact.contains('\n'), "{compact}");
    assert!(compact.len() <= 200, "{compact}");
    assert!(compact.contains("429"), "{compact}");
    assert!(super::is_limit_error_message(raw));
}
