//! Connection-bound startup choices. Receipts contain identities, never credentials.
use crate::server::{SessionAgents, client_writer::write_direct_event};
use crate::{
    agent::Agent,
    auth::account_selectors,
    protocol::{Request, ServerEvent},
};
use account_selectors::StartupAccountRequest;
use anyhow::{Context, Result, ensure};
use jcode_provider_core::{AccountPin, CredentialMode};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedMutexGuard, mpsc};

const MAX_AGE: Duration = Duration::from_secs(600);
type Pins = BTreeMap<String, AccountPin>;
type Key = (PathBuf, String, String);
type Receipts = HashMap<Key, Arc<Receipt>>;
static RECEIPTS: OnceLock<StdMutex<Receipts>> = OnceLock::new();

#[cfg(test)]
#[path = "account_startup_tests.rs"]
mod tests;

#[derive(Clone, PartialEq)]
struct SavedChoice {
    model: Option<String>,
    provider: Option<String>,
    route: Option<String>,
    pins: Pins,
}
impl SavedChoice {
    fn stable_route(route: Option<&str>, pins: &Pins) -> Option<String> {
        route.map(|route| {
            if let Some((method, _)) = route.split_once('@')
                && let Some(kind) = crate::provider::account_routes::oauth_account_family(method)
                && pins
                    .get(kind.key())
                    .is_some_and(|pin| pin.record_id.is_some())
            {
                method.to_owned()
            } else {
                route.to_owned()
            }
        })
    }
    fn of(session: &crate::session::Session) -> Self {
        let mut pins = session.account_pins.clone();
        for pin in pins.values_mut() {
            if pin.record_id.is_some() {
                pin.label.clear();
            }
        }
        Self {
            model: session.model.clone(),
            provider: session.provider_key.clone(),
            route: Self::stable_route(session.route_api_method.as_deref(), &pins),
            pins,
        }
    }
}
enum Origin {
    Live(String, u64),
    Dormant(SavedChoice),
    New,
}
struct Captured {
    target: Option<String>,
    pins: Pins,
    model: Option<String>,
    origin: Origin,
}
struct Applied {
    generation: String,
    revision: u64,
    model: String,
    provider: String,
    mode: CredentialMode,
    explicit_provider: Option<String>,
    saved: SavedChoice,
}
#[derive(Default)]
struct State {
    session: Option<String>,
    connection: String,
    applied: Option<Applied>,
}
pub(super) struct Receipt {
    home: PathBuf,
    created: Instant,
    request: StartupAccountRequest,
    captured: std::result::Result<Captured, String>,
    state: StdMutex<State>,
    initialization: Arc<Mutex<()>>,
}
pub(super) struct Prepared {
    receipt: Arc<Receipt>,
    connection: String,
    initialization_guard: Option<OwnedMutexGuard<()>>,
}
impl Prepared {
    fn deactivate(&self) {
        let mut state = self
            .receipt
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.connection == self.connection {
            state.connection.clear();
        }
    }
}
impl Drop for Prepared {
    fn drop(&mut self) {
        self.deactivate();
    }
}

pub(super) fn disconnected(prepared: &Option<Prepared>) {
    if let Some(prepared) = prepared {
        prepared.deactivate();
    }
}

pub(super) fn is_capture(request: &Request) -> bool {
    matches!(request, Request::RuntimeCommand { command, args, .. }
        if command == "ssh_account" && args.first().is_some_and(|op| matches!(op.as_str(), "startup-capture" | "startup-resume")))
}

fn capture(request: &Request, sessions: &SessionAgents) -> Result<Arc<Receipt>> {
    let Request::RuntimeCommand { args, .. } = request else {
        anyhow::bail!("Missing startup command")
    };
    ensure!(
        args.len() == 2 && args[1].len() <= 16_384,
        "Invalid startup account capture"
    );
    let input: StartupAccountRequest = serde_json::from_str(&args[1])?;
    ensure!(
        uuid::Uuid::parse_str(&input.attempt).is_ok()
            && !input.client_instance_id.is_empty()
            && input.client_instance_id.len() <= 256,
        "Invalid startup account attempt"
    );
    ensure!(
        !input.selectors.is_empty()
            && input.selectors.len() <= 2
            && input
                .selectors
                .iter()
                .all(|value| !value.trim().is_empty() && value.len() <= 256),
        "Use one startup account per provider"
    );
    ensure!(
        input
            .target_session_id
            .as_ref()
            .is_none_or(|value| !value.is_empty() && value.len() <= 256)
            && input
                .model
                .as_ref()
                .is_none_or(|value| !value.trim().is_empty() && value.len() <= 1024),
        "Invalid startup session or model"
    );
    let key = (
        std::path::absolute(crate::storage::jcode_dir()?)?,
        input.client_instance_id.clone(),
        input.attempt.clone(),
    );
    // Observe the window before another attempt can hold the receipt lock.
    let pending_origin = if args[0] == "startup-capture" {
        (|| -> Result<_> {
            let target = input
                .target_session_id
                .as_deref()
                .map(|target| {
                    if sessions.turn_observer(target).is_some() {
                        Ok(target.to_owned())
                    } else {
                        crate::session::find_session_by_name_or_id(target)
                    }
                })
                .transpose()?;
            let origin = match target.as_deref() {
                Some(target) => match sessions.turn_observer(target) {
                    Some(observer) => Origin::Live(
                        observer.runtime_generation().into(),
                        observer.user_choice_revision(),
                    ),
                    None => Origin::Dormant(SavedChoice::of(
                        &crate::session::Session::load_startup_stub(target)?,
                    )),
                },
                None => Origin::New,
            };
            Ok((target, origin))
        })()
    } else {
        Err(anyhow::anyhow!(
            "Startup resume cannot recapture its origin"
        ))
    };
    let mut receipts = RECEIPTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    receipts.retain(|_, receipt| receipt.created.elapsed() < MAX_AGE);
    if let Some(receipt) = receipts.get(&key) {
        ensure!(
            receipt.request == input,
            "Startup attempt arguments changed"
        );
        return Ok(receipt.clone());
    }
    ensure!(
        args[0] == "startup-capture",
        "Startup account receipt is missing or expired; restart with an explicit account choice"
    );
    ensure!(
        receipts.len() < 128,
        "Too many pending startup account attempts"
    );
    // Capture before resolving credentials or waiting for the Agent lock.
    let captured = (|| -> Result<Captured> {
        let (target, origin) = pending_origin?;
        let pins = account_selectors::resolve(&input.selectors)?;
        let model = input
            .model
            .as_deref()
            .map(|model| account_selectors::capture_model(model, &pins))
            .transpose()?;
        Ok(Captured {
            target,
            pins,
            model,
            origin,
        })
    })()
    .map_err(|error| format!("{error:#}"));
    let receipt = Arc::new(Receipt {
        home: key.0.clone(),
        created: Instant::now(),
        request: input,
        captured,
        state: Default::default(),
        initialization: Arc::new(Mutex::new(())),
    });
    receipts.insert(key, receipt.clone());
    Ok(receipt)
}

pub(super) async fn receive(
    request: &Request,
    sessions: &SessionAgents,
    writer: &Arc<Mutex<crate::transport::WriteHalf>>,
    current: &mut Option<Arc<Receipt>>,
) -> Result<()> {
    let result = capture(request, sessions).and_then(|receipt| {
        ensure!(current.as_ref().is_none_or(|old| Arc::ptr_eq(old, &receipt)), "One startup attempt is allowed per connection");
        receipt.captured.as_ref().map_err(|message| anyhow::anyhow!("{message}"))?;
        let session = receipt.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).session.clone();
        let data = serde_json::json!({"startup_account": {"attempt": receipt.request.attempt, "session_id": session}});
        *current = Some(receipt);
        Ok(data)
    });
    let event = match result {
        Ok(data) => ServerEvent::RuntimeCommandResult {
            id: request.id(),
            command: "ssh_account".into(),
            data,
            message: String::new(),
        },
        Err(error) => ServerEvent::Error {
            id: request.id(),
            message: format!("{error:#}"),
            retry_after_secs: None,
        },
    };
    write_direct_event(writer, &event).await
}

pub(super) async fn prepare(
    receipt: Option<Arc<Receipt>>,
    request: &mut Request,
    connection: &str,
) -> Result<Option<Prepared>> {
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    let initialization = receipt.initialization.clone().lock_owned().await;
    ensure!(
        receipt.home == std::path::absolute(crate::storage::jcode_dir()?)?,
        "Runtime account home changed during startup"
    );
    ensure!(
        receipt.created.elapsed() < MAX_AGE,
        "Startup account receipt expired"
    );
    let Request::Subscribe {
        client_instance_id,
        target_session_id,
        ..
    } = request
    else {
        anyhow::bail!("Startup account capture must be followed by Subscribe")
    };
    ensure!(
        client_instance_id.as_deref() == Some(receipt.request.client_instance_id.as_str()),
        "Startup account client changed"
    );
    ensure!(
        *target_session_id == receipt.request.target_session_id,
        "Startup account target changed"
    );
    {
        let mut state = receipt
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.session.is_none() {
            state.session = receipt
                .captured
                .as_ref()
                .map_err(|message| anyhow::anyhow!("{message}"))?
                .target
                .clone();
        }
        *target_session_id = state.session.clone();
        state.connection = connection.into();
    }
    Ok(Some(Prepared {
        receipt,
        connection: connection.into(),
        initialization_guard: Some(initialization),
    }))
}

pub(super) fn registered(prepared: &mut Option<Prepared>, session: &str) {
    if let Some(prepared) = prepared {
        prepared
            .receipt
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .session
            .get_or_insert_with(|| session.into());
        prepared.initialization_guard = None;
    }
}

fn apply(receipt: &Receipt, connection: &str, agent: &mut Agent) -> Result<serde_json::Value> {
    ensure!(
        receipt.home == std::path::absolute(crate::storage::jcode_dir()?)?,
        "Runtime account home changed during startup"
    );
    ensure!(
        receipt.created.elapsed() < MAX_AGE,
        "Startup account receipt expired"
    );
    let captured = receipt
        .captured
        .as_ref()
        .map_err(|message| anyhow::anyhow!("{message}"))?;
    let mut state = receipt
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ensure!(
        state.connection == connection && state.session.as_deref() == Some(agent.session_id()),
        "Startup attempt is no longer attached to this session"
    );
    let observer = agent.server_turn_observer();
    let revision = observer.user_choice_revision();
    ensure!(revision < u64::MAX, "Window choice generation exhausted");
    account_selectors::normalize(&captured.pins)?;
    // A same-workspace relogin gets a new record; startup must not adopt it as the captured one.
    if let Some(id) = captured
        .pins
        .get(jcode_provider_core::AccountProviderKind::OpenAi.key())
        .and_then(|pin| pin.record_id.as_ref())
    {
        ensure!(
            crate::auth::codex::list_accounts()?
                .iter()
                .any(|account| account.record_id.as_ref() == Some(id)),
            "Captured OpenAI account was replaced after startup; select the workspace again"
        );
    }
    if let Some(applied) = &state.applied {
        let provider = agent.provider_handle();
        // A recreated runtime cannot prove that no intervening window choice occurred.
        ensure!(
            applied.generation == observer.runtime_generation()
                && applied.revision == revision
                && applied.model == agent.provider_model()
                && applied.provider == agent.provider_name()
                && applied.mode == provider.credential_mode()
                && applied.explicit_provider
                    == SavedChoice::stable_route(
                        provider
                            .explicit_provider_pin_for_current_model()
                            .as_deref(),
                        &agent.session_for_split().account_pins
                    )
                && applied.saved == SavedChoice::of(agent.session_for_split()),
            "Window selection or runtime changed after startup accounts were applied; restart with an explicit account choice"
        );
    } else {
        ensure!(
            match &captured.origin {
                Origin::Live(generation, before) =>
                    generation == observer.runtime_generation() && *before == revision,
                Origin::Dormant(saved) =>
                    revision == 0 && *saved == SavedChoice::of(agent.session_for_split()),
                Origin::New => revision == 0,
            },
            "Window selection changed before startup accounts could be applied"
        );
        agent.apply_startup_account_pins(&captured.pins, captured.model.as_deref())?;
        let provider = agent.provider_handle();
        state.applied = Some(Applied {
            generation: observer.runtime_generation().into(),
            revision: observer.user_choice_revision(),
            model: agent.provider_model(),
            provider: agent.provider_name(),
            mode: provider.credential_mode(),
            explicit_provider: SavedChoice::stable_route(
                provider
                    .explicit_provider_pin_for_current_model()
                    .as_deref(),
                &agent.session_for_split().account_pins,
            ),
            saved: SavedChoice::of(agent.session_for_split()),
        });
    }
    Ok(
        serde_json::json!({"startup_account": {"attempt": receipt.request.attempt, "session_id": agent.session_id(), "applied": true}, "account_window": crate::provider::account_routes::account_window_snapshot(agent.provider_handle().as_ref(), agent.session_for_split())}),
    )
}

pub(super) async fn apply_request(
    request: &Request,
    prepared: &Option<Prepared>,
    agent: &Arc<Mutex<Agent>>,
    connection: &str,
    tx: &mpsc::UnboundedSender<ServerEvent>,
) -> bool {
    let Request::RuntimeCommand { id, command, args } = request else {
        return false;
    };
    if command != "ssh_account" || args.first().is_none_or(|op| op != "startup-apply") {
        return false;
    }
    let receipt = prepared.as_ref().map(|prepared| prepared.receipt.clone());
    let attempt = args.get(1).cloned().filter(|_| args.len() == 2);
    let connection = connection.to_string();
    let id = *id;
    crate::server::provider_control::spawn_deferred_agent_mutation(
        "startup_accounts",
        id,
        agent.clone(),
        tx.clone(),
        move |agent, tx| {
            if tx.is_closed() {
                return;
            }
            let result = (|| {
                let receipt = receipt.context("No startup account capture on this connection")?;
                ensure!(
                    attempt.as_deref() == Some(receipt.request.attempt.as_str()),
                    "Startup account attempt changed"
                );
                apply(&receipt, &connection, agent)
            })();
            let event = match result {
                Ok(data) => ServerEvent::RuntimeCommandResult {
                    id,
                    command: "ssh_account".into(),
                    data,
                    message: String::new(),
                },
                Err(error) => ServerEvent::Error {
                    id,
                    message: format!("{error:#}"),
                    retry_after_secs: None,
                },
            };
            if let Err(error) = tx.send(event) {
                crate::logging::debug(&format!("Startup account client disconnected: {error}"));
                return;
            }
            if let Err(error) = tx.send(ServerEvent::Done { id }) {
                crate::logging::debug(&format!(
                    "Startup account completion client disconnected: {error}"
                ));
            }
        },
    )
    .await;
    true
}
