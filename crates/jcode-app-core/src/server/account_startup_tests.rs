#![allow(clippy::await_holding_lock)]
use super::*;
use crate::{
    auth,
    message::{Message, ToolDefinition},
    provider::{EventStream, Provider},
    tool::Registry,
};
use jcode_provider_core::AccountProviderKind as Kind;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Home {
    overrides: (Option<String>, Option<String>),
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _sandbox: auth::test_sandbox::AuthTestSandbox,
}
impl Home {
    fn new() -> Self {
        let sandbox = auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let keys = [
            "HOME",
            "JCODE_GLOBAL_HOME",
            "XDG_CONFIG_HOME",
            "CLAUDE_CONFIG_DIR",
            "JCODE_RUNTIME_DIR",
            "TMPDIR",
            "XDG_RUNTIME_DIR",
            "JCODE_TEST_SESSION",
        ];
        let saved = keys
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect();
        for key in &keys[..7] {
            std::fs::create_dir_all(sandbox.root().join(key)).unwrap();
            crate::env::set_var(key, sandbox.root().join(key));
        }
        crate::env::set_var("JCODE_TEST_SESSION", "1");
        crate::config::Config::invalidate_cache();
        let overrides = (
            auth::claude::get_active_account_override(),
            auth::codex::get_active_account_override(),
        );
        auth::claude::set_active_account_override(None);
        auth::codex::set_active_account_override(None);
        Self {
            overrides,
            saved,
            _sandbox: sandbox,
        }
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        auth::claude::set_active_account_override(self.overrides.0.take());
        auth::codex::set_active_account_override(self.overrides.1.take());
        for (key, value) in self.saved.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        crate::config::Config::invalidate_cache();
    }
}
fn saved(kind: Kind, label: &str, grant: &str) -> String {
    match kind {
        Kind::Claude => auth::claude::upsert_account(auth::claude::AnthropicAccount {
            record_id: None,
            label: label.into(),
            access: grant.into(),
            refresh: format!("{grant}-refresh"),
            expires: i64::MAX,
            email: None,
            subscription_type: None,
            scopes: vec![],
        }),
        Kind::OpenAi => auth::codex::upsert_account(auth::codex::OpenAiAccount {
            record_id: None,
            label: label.into(),
            access_token: grant.into(),
            refresh_token: format!("{grant}-refresh"),
            expires_at: Some(i64::MAX),
            account_id: Some(grant.into()),
            id_token: None,
            email: None,
        }),
    }
    .unwrap()
}
fn rename(kind: Kind, label: &str, next: &str) {
    auth::account_pins::rename_saved_account(kind.key(), label, next).unwrap();
}
fn remove(kind: Kind, label: &str) {
    match kind {
        Kind::Claude => auth::claude::remove_account(label),
        Kind::OpenAi => auth::codex::remove_account(label),
    }
    .unwrap();
}
struct Api {
    family: Kind,
    oauth: bool,
    pins: StdMutex<Pins>,
    model: StdMutex<String>,
}
#[async_trait::async_trait]
impl Provider for Api {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("bootstrap tests never infer")
    }
    fn name(&self) -> &str {
        match self.family {
            Kind::OpenAi => "OpenAI",
            Kind::Claude => "Anthropic",
        }
    }
    fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }
    fn set_model(&self, model: &str) -> Result<()> {
        *self.model.lock().unwrap() = model.into();
        Ok(())
    }
    fn credential_mode(&self) -> CredentialMode {
        if self.oauth {
            CredentialMode::OAuth
        } else {
            CredentialMode::ApiKey
        }
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(if self.oauth {
            jcode_provider_core::ResolvedCredential::Oauth
        } else {
            jcode_provider_core::ResolvedCredential::ApiKey
        })
    }
    fn account_pin(&self, kind: Kind) -> Option<AccountPin> {
        self.pins.lock().unwrap().get(kind.key()).cloned()
    }
    fn set_account_pin(&self, kind: Kind, pin: Option<AccountPin>) -> Result<()> {
        let mut pins = self.pins.lock().unwrap();
        match pin {
            Some(pin) => {
                pins.insert(kind.key().into(), pin);
            }
            None => {
                pins.remove(kind.key());
            }
        }
        Ok(())
    }
    fn restore_account_pin(&self, kind: Kind, pin: &AccountPin) -> Result<()> {
        self.set_account_pin(kind, Some(pin.clone()))
    }
    fn oauth_account_pin(&self) -> Option<AccountPin> {
        self.account_pin(self.family)
    }
    fn oauth_account_label(&self) -> Option<String> {
        self.oauth_account_pin().map(|pin| pin.label)
    }
    fn set_account_route(
        &self,
        selection: &crate::provider::RouteSelection,
        pin: &AccountPin,
    ) -> Result<()> {
        ensure!(self.oauth, "API must not become OAuth");
        self.set_account_pin(Kind::OpenAi, Some(pin.clone()))?;
        self.set_model(&selection.model)
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            family: self.family,
            oauth: self.oauth,
            pins: StdMutex::new(self.pins.lock().unwrap().clone()),
            model: StdMutex::new(self.model()),
        })
    }
}
fn agent() -> Agent {
    Agent::new(
        Arc::new(Api {
            family: Kind::OpenAi,
            oauth: false,
            pins: Default::default(),
            model: StdMutex::new("initial".into()),
        }),
        Registry::empty(),
    )
}
fn input(selectors: Vec<String>, target: Option<String>) -> StartupAccountRequest {
    StartupAccountRequest {
        attempt: uuid::Uuid::new_v4().to_string(),
        client_instance_id: "private-startup-window".into(),
        target_session_id: target,
        selectors,
        model: Some("openai-api-key:future-startup-model".into()),
    }
}
fn request(input: &StartupAccountRequest, resume: bool) -> Request {
    Request::RuntimeCommand {
        id: 7,
        command: "ssh_account".into(),
        args: vec![
            if resume {
                "startup-resume"
            } else {
                "startup-capture"
            }
            .into(),
            serde_json::to_string(input).unwrap(),
        ],
    }
}
fn subscribe(input: &StartupAccountRequest) -> Request {
    serde_json::from_value(serde_json::json!({"type":"subscribe", "id":8, "working_dir":std::env::current_dir().unwrap(), "client_instance_id":input.client_instance_id, "target_session_id":input.target_session_id})).unwrap()
}
async fn bind(
    receipt: Arc<Receipt>,
    input: &StartupAccountRequest,
    connection: &str,
    session: &str,
) -> Option<Prepared> {
    let mut subscribe = subscribe(input);
    let mut prepared = prepare(Some(receipt), &mut subscribe, connection)
        .await
        .unwrap();
    registered(&mut prepared, session);
    prepared
}

#[tokio::test]
async fn lost_capture_and_apply_ack_keep_identity_after_rename_and_label_reuse() {
    for kind in Kind::ALL {
        let _home = Home::new();
        let label = saved(kind, "bootstrap-original", "offline-original");
        let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
        let input = input(vec![label.clone()], None);
        let receipt = capture(&request(&input, false), &sessions).unwrap();
        let original = receipt.captured.as_ref().unwrap().pins[kind.key()].clone();
        rename(kind, &label, "bootstrap-renamed");
        saved(kind, &label, "offline-replacement");
        let recovered = capture(&request(&input, true), &sessions).unwrap();
        assert!(Arc::ptr_eq(&receipt, &recovered));
        let mut agent = agent();
        let session = agent.session_id().to_string();
        let mut first = bind(receipt.clone(), &input, "first", &session).await;
        assert!(
            apply(&receipt, "first", &mut agent).unwrap()["startup_account"]["applied"]
                .as_bool()
                .unwrap()
        );
        let selected = &agent.session_for_split().account_pins[kind.key()];
        assert_eq!(selected.record_id, original.record_id);
        assert_eq!(selected.label, "bootstrap-renamed");
        assert_eq!(
            agent.provider_handle().credential_mode(),
            CredentialMode::ApiKey
        );
        assert_eq!(
            crate::session::Session::load(&session)
                .unwrap()
                .account_pins[kind.key()]
            .record_id,
            original.record_id
        );
        let revision = agent.server_turn_observer().user_choice_revision();
        first.take();
        let _second = bind(
            recovered,
            &input,
            "second",
            "must-not-replace-first-session",
        )
        .await;
        assert!(apply(&receipt, "first", &mut agent).is_err());
        apply(&receipt, "second", &mut agent).unwrap();
        assert_eq!(
            agent.server_turn_observer().user_choice_revision(),
            revision
        );
        agent.set_model("later-user-model").unwrap();
        assert!(apply(&receipt, "second", &mut agent).is_err());
        remove(kind, "bootstrap-renamed");
        assert!(apply(&receipt, "second", &mut agent).is_err());
    }
}

#[tokio::test]
async fn capture_while_busy_preserves_later_manual_choice_and_deferred_disconnect() {
    for cancel in [false, true] {
        let _home = Home::new();
        let label = saved(Kind::OpenAi, "bootstrap-busy", "offline-busy");
        let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
        let agent = Arc::new(Mutex::new(agent()));
        let session = agent.lock().await.session_id().to_string();
        sessions
            .register_new(session.clone(), agent.clone())
            .await
            .unwrap();
        let mut held = agent.clone().lock_owned().await;
        let input = input(vec![label], Some(session.clone()));
        let receipt = capture(&request(&input, false), &sessions).unwrap();
        let prepared = bind(receipt.clone(), &input, "busy", &session).await;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let apply_request_frame = Request::RuntimeCommand {
            id: 20,
            command: "ssh_account".into(),
            args: vec!["startup-apply".into(), input.attempt.clone()],
        };
        assert!(apply_request(&apply_request_frame, &prepared, &agent, "busy", &tx).await);
        let before = held.provider_model();
        if cancel {
            rx.close();
        } else {
            held.set_model("manual-wins").unwrap();
        }
        drop(held);
        // Taking the FIFO Agent lock proves the queued mutation has completed.
        let held = agent.lock().await;
        assert_eq!(
            held.provider_model(),
            if cancel { before } else { "manual-wins".into() }
        );
        assert!(held.session_for_split().account_pins.is_empty());
        if !cancel {
            assert!(matches!(
                rx.recv().await,
                Some(ServerEvent::Error { id: 20, .. })
            ));
        }
        assert!(receipt.state.lock().unwrap().applied.is_none());
    }
}

#[tokio::test]
async fn missing_expired_changed_or_wrong_session_receipts_never_recapture_or_apply() {
    let _home = Home::new();
    let label = saved(Kind::Claude, "bootstrap-context", "offline-context");
    let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    let input = input(vec![label.clone()], None);
    assert!(capture(&request(&input, true), &sessions).is_err());
    let receipt = capture(&request(&input, false), &sessions).unwrap();
    let mut changed = input.clone();
    changed.selectors = vec!["other-label".into()];
    assert!(capture(&request(&changed, false), &sessions).is_err());
    let mut wrong = subscribe(&input);
    if let Request::Subscribe {
        client_instance_id, ..
    } = &mut wrong
    {
        *client_instance_id = Some("other-window".into());
    }
    assert!(
        prepare(Some(receipt.clone()), &mut wrong, "wrong")
            .await
            .is_err()
    );
    let mut agent = agent();
    let _bound = bind(receipt.clone(), &input, "right", "different-session").await;
    assert!(apply(&receipt, "right", &mut agent).is_err());
    remove(Kind::Claude, &label);
    saved(Kind::Claude, &label, "offline-new-grant");
    assert!(apply(&receipt, "right", &mut agent).is_err());
    let mut receipts = RECEIPTS.get().unwrap().lock().unwrap();
    receipts.retain(|_, row| !Arc::ptr_eq(row, &receipt));
    drop(receipts);
    assert!(capture(&request(&input, true), &sessions).is_err());
}

#[tokio::test]
async fn actual_connection_captures_before_subscribe_then_applies_and_persists_without_inference() {
    for target in ["new", "saved-selfdev", "short-name"] {
        let _home = Home::new();
        let label = saved(Kind::OpenAi, "socket-startup", "offline-socket-grant");
        let prepared = if target == "new" {
            None
        } else {
            let mut session = crate::session::Session::create(None, None);
            session.set_canary("self-dev");
            session.save_prepared().unwrap();
            Some(session.id)
        };
        let requested = prepared.as_ref().map(|session| {
            if target == "short-name" {
                crate::id::extract_session_name(session).unwrap().to_owned()
            } else {
                session.clone()
            }
        });
        let input = input(vec![label.clone()], requested);
        let socket = _home._sandbox.root().join("startup.sock");
        let provider = Arc::new(Api {
            family: Kind::OpenAi,
            oauth: false,
            pins: Default::default(),
            model: StdMutex::new("initial".into()),
        });
        let server = crate::server::Server::new_with_paths(
            provider,
            socket.clone(),
            socket.with_extension("debug"),
        );
        let runtime = crate::server::runtime::ServerRuntime::from_server(&server);
        let listener = crate::transport::Listener::bind(&socket).unwrap();
        let accept = runtime.spawn_main_accept_loop(listener);
        let stream = crate::transport::Stream::connect(&socket).await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        writer
            .write_all(encode(&request(&input, false)).as_bytes())
            .await
            .unwrap();
        let ServerEvent::RuntimeCommandResult { data, .. } =
            read_result(&mut reader, 7, false).await
        else {
            unreachable!()
        };
        assert_eq!(
            data["startup_account"]["session_id"],
            serde_json::json!(prepared)
        );
        // The account UUID is captured before attaching to a session.
        rename(Kind::OpenAi, &label, "socket-renamed");
        saved(Kind::OpenAi, &label, "offline-socket-replacement");
        writer
            .write_all(encode(&request(&input, true)).as_bytes())
            .await
            .unwrap();
        let ServerEvent::RuntimeCommandResult { data, .. } =
            read_result(&mut reader, 7, false).await
        else {
            unreachable!()
        };
        assert_eq!(
            data["startup_account"]["session_id"],
            serde_json::json!(prepared)
        );
        writer
            .write_all(encode(&subscribe(&input)).as_bytes())
            .await
            .unwrap();
        writer
            .write_all(encode(&Request::GetHistory { id: 9 }).as_bytes())
            .await
            .unwrap();
        let initial = read_result(&mut reader, 9, true).await;
        let ServerEvent::History { session_id, .. } = initial else {
            unreachable!()
        };
        if let Some(prepared) = prepared {
            assert_eq!(session_id, prepared);
        }
        writer
            .write_all(
                encode(&Request::RuntimeCommand {
                    id: 20,
                    command: "ssh_account".into(),
                    args: vec!["startup-apply".into(), input.attempt],
                })
                .as_bytes(),
            )
            .await
            .unwrap();
        let ServerEvent::RuntimeCommandResult { data, .. } =
            read_result(&mut reader, 20, false).await
        else {
            unreachable!()
        };
        assert_eq!(data["startup_account"]["session_id"], session_id);
        assert_eq!(
            data["account_window"]["accounts"]["openai"]["pin"]["label"],
            "socket-renamed"
        );
        assert_eq!(
            crate::session::Session::load(&session_id)
                .unwrap()
                .account_pins["openai"]
                .label,
            "socket-renamed"
        );
        writer
            .write_all(encode(&Request::GetHistory { id: 21 }).as_bytes())
            .await
            .unwrap();
        let ServerEvent::History { provider_model, .. } = read_result(&mut reader, 21, true).await
        else {
            unreachable!()
        };
        assert_eq!(
            provider_model.as_deref(),
            Some("openai-api-key:future-startup-model")
        );
        drop(writer);
        runtime.shutdown().await;
        accept.await.unwrap();
    }
}

#[tokio::test]
async fn applied_receipt_follows_actual_native_route_rename_without_restoring_old_label() {
    let _home = Home::new();
    let label = saved(Kind::OpenAi, "native-bootstrap", "offline-native");
    let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    let mut input = input(vec![label.clone()], None);
    input.model = Some("openai-oauth:future-native-model".into());
    let receipt = capture(&request(&input, false), &sessions).unwrap();
    let mut agent = Agent::new(
        Arc::new(Api {
            family: Kind::OpenAi,
            oauth: true,
            pins: Default::default(),
            model: StdMutex::new("initial".into()),
        }),
        Registry::empty(),
    );
    let session = agent.session_id().to_string();
    let _bound = bind(receipt.clone(), &input, "native", &session).await;
    apply(&receipt, "native", &mut agent).unwrap();
    crate::server::runtime_ssh_accounts::execute(
        &mut agent,
        "ssh_account",
        &[
            "rename".into(),
            "openai".into(),
            label.clone(),
            "native-renamed".into(),
        ],
    )
    .await
    .unwrap();
    saved(Kind::OpenAi, &label, "offline-native-replacement");
    let revision = agent.server_turn_observer().user_choice_revision();
    apply(&receipt, "native", &mut agent).unwrap();
    assert_eq!(
        agent.session_for_split().account_pins["openai"].label,
        "native-renamed"
    );
    assert_eq!(
        agent.server_turn_observer().user_choice_revision(),
        revision
    );
}

#[tokio::test]
async fn dormant_session_restoration_and_parallel_initialization_keep_the_captured_target() {
    let _home = Home::new();
    let label = saved(Kind::OpenAi, "dormant-startup", "offline-dormant");
    let mut original = agent();
    original.set_model("saved-original-model").unwrap();
    let session = original.session_id().to_string();
    original.mark_closed();
    let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    let alias = crate::id::extract_session_name(&session)
        .unwrap()
        .to_owned();
    assert_eq!(
        crate::session::find_session_by_name_or_id(&alias).unwrap(),
        session
    );
    let input = input(vec![label], Some(alias));
    let receipt = capture(&request(&input, false), &sessions).unwrap();
    let mut first_request = subscribe(&input);
    let mut first = prepare(Some(receipt.clone()), &mut first_request, "first")
        .await
        .unwrap();
    let mut second_request = subscribe(&input);
    let _second = {
        let second = prepare(Some(receipt.clone()), &mut second_request, "second");
        tokio::pin!(second);
        tokio::select! { result = &mut second => panic!("initialization raced: {}", result.is_ok()), _ = tokio::time::sleep(Duration::from_millis(20)) => {} }
        registered(&mut first, "placeholder-is-not-the-resume-target");
        second.await.unwrap()
    };
    let mut resumed = agent();
    resumed.restore_session(&session).unwrap();
    apply(&receipt, "second", &mut resumed).unwrap();
    assert_eq!(resumed.session_id(), session);
    assert!(
        matches!(second_request, Request::Subscribe { target_session_id:Some(target), .. } if target == session)
    );
}

#[tokio::test]
async fn expired_receipt_cannot_resume_or_apply() {
    let _home = Home::new();
    let label = saved(Kind::Claude, "expired-startup", "offline-expired");
    let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    let input = input(vec![label], None);
    let captured = Captured {
        target: None,
        pins: account_selectors::resolve(&input.selectors).unwrap(),
        model: None,
        origin: Origin::New,
    };
    let expired = Arc::new(Receipt {
        home: std::path::absolute(crate::storage::jcode_dir().unwrap()).unwrap(),
        created: Instant::now() - MAX_AGE,
        request: input.clone(),
        captured: Ok(captured),
        state: Default::default(),
        initialization: Arc::new(Mutex::new(())),
    });
    let key = (
        std::path::absolute(crate::storage::jcode_dir().unwrap()).unwrap(),
        input.client_instance_id.clone(),
        input.attempt.clone(),
    );
    RECEIPTS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(key, expired.clone());
    assert!(capture(&request(&input, true), &sessions).is_err());
    assert!(
        prepare(Some(expired.clone()), &mut subscribe(&input), "expired")
            .await
            .is_err()
    );
    let mut agent = agent();
    assert!(apply(&expired, "expired", &mut agent).is_err());
    assert!(agent.session_for_split().account_pins.is_empty());
}

#[tokio::test]
async fn actual_disconnected_socket_does_not_apply_queued_startup_selection() {
    let _home = Home::new();
    let label = saved(Kind::OpenAi, "socket-cancel", "offline-socket-cancel");
    let original = Arc::new(Mutex::new(agent()));
    original
        .lock()
        .await
        .set_model("manual-original-model")
        .unwrap();
    let session = original.lock().await.session_id().to_owned();
    let input = input(vec![label], Some(session.clone()));
    let socket = _home._sandbox.root().join("cancel.sock");
    let server = crate::server::Server::new_with_paths(
        original.lock().await.provider_handle(),
        socket.clone(),
        socket.with_extension("debug"),
    );
    server
        .sessions
        .register_new(session.clone(), original.clone())
        .await
        .unwrap();
    let runtime = crate::server::runtime::ServerRuntime::from_server(&server);
    let accept = runtime.spawn_main_accept_loop(crate::transport::Listener::bind(&socket).unwrap());
    let stream = crate::transport::Stream::connect(&socket).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    writer
        .write_all(encode(&request(&input, false)).as_bytes())
        .await
        .unwrap();
    read_result(&mut reader, 7, false).await;
    writer
        .write_all(encode(&subscribe(&input)).as_bytes())
        .await
        .unwrap();
    read_result(&mut reader, 8, true).await;
    let held = original.lock().await;
    writer
        .write_all(
            encode(&Request::RuntimeCommand {
                id: 20,
                command: "ssh_account".into(),
                args: vec!["startup-apply".into(), input.attempt],
            })
            .as_bytes(),
        )
        .await
        .unwrap();
    writer
        .write_all(encode(&Request::Ping { id: 21 }).as_bytes())
        .await
        .unwrap();
    // The actor answers Ping only after the preceding apply enrolled in the FIFO.
    read_result(&mut reader, 21, false).await;
    drop(writer);
    drop(reader);
    let closed = crate::storage::runtime_dir()
        .join("recent-window-closures")
        .join(format!("{session}.json"));
    tokio::time::timeout(Duration::from_secs(1), async {
        while !closed.is_file() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(held);
    let held = original.lock().await;
    assert_eq!(held.provider_model(), "manual-original-model");
    assert!(held.session_for_split().account_pins.is_empty());
    drop(held);
    runtime.shutdown().await;
    accept.await.unwrap();
}

#[tokio::test]
async fn existing_connection_cannot_apply_into_a_different_auth_home_with_copied_ids() {
    let _home = Home::new();
    let label = saved(Kind::OpenAi, "home-startup", "offline-home");
    let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    let input = input(vec![label], None);
    let receipt = capture(&request(&input, false), &sessions).unwrap();
    let mut agent = agent();
    let session = agent.session_id().to_string();
    let _bound = bind(receipt.clone(), &input, "home", &session).await;
    let original = crate::storage::jcode_dir().unwrap();
    let other = original.join("another-auth-home");
    std::fs::create_dir(&other).unwrap();
    std::fs::copy(
        original.join("openai-auth.json"),
        other.join("openai-auth.json"),
    )
    .unwrap();
    crate::env::set_var("JCODE_HOME", &other);
    let result = apply(&receipt, "home", &mut agent);
    crate::env::set_var("JCODE_HOME", &original);
    assert!(
        result.is_err(),
        "a copied UUID is not authority to change auth homes"
    );
    assert!(agent.session_for_split().account_pins.is_empty());
    assert_eq!(agent.provider_model(), "initial");
}

#[tokio::test]
async fn runtime_replacement_refuses_replay_even_when_saved_choices_match() {
    let _home = Home::new();
    let label = saved(Kind::OpenAi, "runtime-startup", "offline-runtime");
    let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    let input = input(vec![label], None);
    let receipt = capture(&request(&input, false), &sessions).unwrap();
    let mut original = agent();
    let session = original.session_id().to_owned();
    let _bound = bind(receipt.clone(), &input, "runtime", &session).await;
    apply(&receipt, "runtime", &mut original).unwrap();
    let saved = SavedChoice::of(original.session_for_split());
    original.mark_closed();
    let mut replacement = agent();
    replacement.restore_session(&session).unwrap();
    assert!(SavedChoice::of(replacement.session_for_split()) == saved);
    let error = apply(&receipt, "runtime", &mut replacement).unwrap_err();
    assert!(error.to_string().contains("runtime changed"));
    replacement.mark_closed();
}

fn encode(request: &Request) -> String {
    serde_json::to_string(request).unwrap() + "\n"
}
async fn read_result(
    reader: &mut BufReader<crate::transport::ReadHalf>,
    id: u64,
    history: bool,
) -> ServerEvent {
    tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                let event: ServerEvent = serde_json::from_str(&line).unwrap();
                if matches!(&event, ServerEvent::Error { .. }) { panic!("unexpected bootstrap error: {event:?}"); }
                if matches!(&event, ServerEvent::RuntimeCommandResult { id: actual, .. } | ServerEvent::Pong { id: actual, .. } if !history && *actual == id)
                    || matches!(&event, ServerEvent::History { id: actual, .. } if history && *actual == id) { return event; }
            }
        }).await.unwrap()
}

#[path = "account_startup_review_tests.rs"]
mod startup_review_tests;
