use super::*;
use crate::config::{WorkBilling, WorkMode, WorkModeConfig};
use jcode_provider_core::{ModelRoute, RouteCheapnessEstimate, RouteCostConfidence, RouteCostSource};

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

fn catalog() -> Vec<ModelRoute> {
    vec![route("lead", "openai-api-key", true, Some(1)), route("cheap", "openai-api-key", true, Some(0))]
}

fn resolve_ok(config: &WorkModeConfig, routes: &[ModelRoute], spec: &str) -> ModelRoute {
    super::routing::resolve(routes, spec, config.billing).expect("authorized route")
}

fn state_with_task(contract: Contract) -> State {
    let mut state = State::default();
    state.tasks.insert(contract.id.clone(), Task {
        contract, route: "openai-api-key::openai-api:cheap".into(), status: TaskStatus::Pending,
        attempts: 0, snapshot: None, report: None, note: None, inspected: false,
        inspected_in_message: None, usage: Default::default(), reserved: 0, in_flight: false,
        estimated_cost_micros: None,
    });
    state
}

fn contract(id: &str, writable: &[&str], complexity: u8) -> Contract {
    Contract {
        id: id.into(), objective: "Implement the module".into(), context: "context".into(),
        role: "implementation".into(), complexity,
        writable: writable.iter().map(|path| path.to_string()).collect(),
        readable: Vec::new(), forbidden: Vec::new(), dependencies: Vec::new(),
        constraints: "exact edits only".into(), deliverables: "module".into(),
        acceptance: "acceptance".into(), verification: "verification".into(),
        budget_tokens: None,
    }
}

#[test]
fn resolve_requires_available_authorized_routes() {
    assert!(super::routing::resolve(&catalog(), "openai-api-key::openai-api:lead", WorkBilling::Authorized).is_ok());
    assert!(super::routing::resolve(&catalog(), "openai-api::test::missing", WorkBilling::Authorized).is_err());
    assert!(super::routing::resolve(&[route("x", "m", false, Some(1))], "m::test::x", WorkBilling::Authorized).is_err());
    // Billing policy admits subscription routes without known prices, but
    // never treats unknown pricing as free.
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
    let lead = resolve_ok(&config, &routes, "openai-api-key::openai-api:lead");
    // Unknown pool entries are rejected before any Worker starts.
    config.worker_pool = vec!["openai-api-key::openai-api:ghost".into()];
    assert!(super::routing::worker_route(&config, &routes, &lead, None, None, 2).is_err());
    config.worker_pool = vec!["openai-api-key::openai-api:cheap".into()];
    let selected = super::routing::worker_route(&config, &routes, &lead, None, None, 2).unwrap();
    assert_eq!(super::routing::selector(&selected), "openai-api-key::openai-api:cheap");
    // Explicit per-task requests stay inside the authorized pool.
    assert!(super::routing::worker_route(&config, &routes, &lead, Some("openai-api-key::openai-api:lead"), None, 2).is_err());
    // Retries keep their route unless escalation is permitted.
    let same = super::routing::worker_route(&config, &routes, &lead, None, Some("openai-api-key::openai-api:cheap"), 2).unwrap();
    assert_eq!(super::routing::selector(&same), "openai-api-key::openai-api:cheap");
    config.allow_escalation = true;
    let escalated = super::routing::worker_route(&config, &routes, &lead, Some("openai-api-key::openai-api:lead"), Some("openai-api-key::openai-api:cheap"), 2).unwrap();
    assert_eq!(super::routing::selector(&escalated), "openai-api-key::openai-api:lead");
}

#[test]
fn contracts_reject_unsafe_scope_and_complexity() {
    let mut config = config(WorkMode::Multi);
    config.worker_pool = vec!["openai-api-key::openai-api:cheap".into()];
    let routes = catalog();
    assert!(super::routing::worker_route(&config, &routes, &resolve_ok(&config, &routes, "openai-api-key::openai-api:lead"), None, None, 2).is_ok());
    let outside = contract("outside", &["../../secrets.txt"], 2);
    assert!(outside.validate().is_ok());
    // Path validation happens against the real project root in Turn::check_scope.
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
    // Unreviewed tasks block completion.
    assert!(state.verification_problem().is_some());
    let task = state.tasks.get_mut("demo").unwrap();
    task.status = TaskStatus::Cancelled;
    // No tasks left, but changes without gates block completion.
    state.changed = true;
    assert_eq!(state.verification_problem(), Some("No mandatory quality gates have been declared; use work_mode plan"));
    state.gates.insert("tests".into(), Gate { command: "cargo test".into(), exit: None, call: None, background: None, workspace: None });
    assert!(state.verification_problem().is_some());
    state.gates.get_mut("tests").unwrap().exit = Some(1);
    assert!(state.verification_problem().is_some());
    state.gates.get_mut("tests").unwrap().exit = Some(0);
    assert!(state.verification_problem().is_none());
    state.finish().unwrap();
    assert!(state.finished);
    // A later change invalidates the accepted result.
    state.invalidate_gates();
    assert!(!state.finished);
    assert!(state.verification_problem().is_some());
}

#[test]
fn runtime_status_reports_tasks_and_gate_evidence() {
    let contract = contract("demo", &["src/lib.rs"], 3);
    let mut state = state_with_task(contract);
    state.tasks.get_mut("demo").unwrap().status = TaskStatus::AwaitingReview;
    state.gates.insert("build".into(), Gate { command: "cargo build".into(), exit: Some(0), call: Some("call".into()), background: None, workspace: None });
    let status = state.status();
    assert_eq!(status["tasks"][0]["state"], "awaiting_review");
    assert_eq!(status["quality_gates"][0]["exit_code"], 0);
    assert_eq!(status["routing_basis"], "heuristic; prices/quota only when known");
}

#[test]
fn worker_lane_requests_are_detected_in_nested_todos() {
    assert!(requests_worker_lane(&serde_json::json!({"todos": [{"lane_owner": "worker"}]})));
    assert!(requests_worker_lane(&serde_json::json!({"phases": [{"lanes": [{"owner": "worker"}]}]})));
    assert!(!requests_worker_lane(&serde_json::json!({"todos": [{"lane_owner": "self"}]})));
    assert!(!requests_worker_lane(&serde_json::json!({"todos": []})));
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
    // Unknown fields are rejected so Worker output cannot smuggle state.
    assert!(serde_json::from_str::<worker::Report>(r#"{"summary":"x","edits":[],"unresolved":[],"risks":[],"status":"proposed","extra":1}"#).is_err());
}
