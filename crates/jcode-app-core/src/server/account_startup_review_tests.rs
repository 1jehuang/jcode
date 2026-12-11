use super::*;

#[tokio::test]
async fn startup_qualified_model_with_other_provider_selector_keeps_the_captured_login() {
    for removed in [false, true] {
        let _home = Home::new();
        let label = saved(Kind::OpenAi, "qualified-work", "offline-qualified-original");
        let other = saved(Kind::Claude, "explicit-claude", "offline-other-provider");
        let original = auth::account_pins::openai_pin(&label).unwrap();
        let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
        let mut input = input(vec![other], None);
        input.model = Some(format!("openai-oauth@{label}:future-qualified-model"));
        let receipt = capture(&request(&input, false), &sessions).unwrap();
        let captured = receipt.captured.as_ref().unwrap();
        assert_eq!(
            captured.model.as_deref(),
            Some("openai-oauth:future-qualified-model")
        );
        assert_eq!(captured.pins["openai"].record_id, original.record_id);
        assert!(captured.pins.contains_key("claude"));
        rename(Kind::OpenAi, &label, "qualified-renamed");
        saved(Kind::OpenAi, &label, "offline-qualified-replacement");
        if removed {
            remove(Kind::OpenAi, "qualified-renamed");
        }
        let recovered = capture(&request(&input, true), &sessions).unwrap();
        assert!(Arc::ptr_eq(&receipt, &recovered));
        let provider = Arc::new(Api {
            family: Kind::OpenAi,
            oauth: true,
            pins: Default::default(),
            model: StdMutex::new("initial".into()),
        });
        let mut agent = Agent::new(provider.clone(), Registry::empty());
        let session = agent.session_id().to_string();
        let _bound = bind(recovered, &input, "qualified-startup", &session).await;
        let before = SavedChoice::of(agent.session_for_split());
        let applied = apply(&receipt, "qualified-startup", &mut agent);
        if removed {
            assert!(applied.is_err());
            assert!(SavedChoice::of(agent.session_for_split()) == before);
            assert!(provider.account_pin(Kind::OpenAi).is_none());
            assert!(receipt.state.lock().unwrap().applied.is_none());
        } else {
            applied.unwrap();
            let selected = &agent.session_for_split().account_pins["openai"];
            assert_eq!(selected.label, "qualified-renamed");
            assert_eq!(selected.record_id, original.record_id);
            assert_eq!(provider.account_pin(Kind::OpenAi), Some(selected.clone()));
            assert_eq!(agent.provider_model(), "future-qualified-model");
            assert_eq!(
                agent.session_for_split().route_api_method.as_deref(),
                Some("openai-oauth@qualified-renamed")
            );
            assert!(
                agent
                    .session_for_split()
                    .account_pins
                    .contains_key("claude")
            );
        }
    }
}

#[tokio::test]
async fn prepared_session_default_initialization_preserves_later_saved_and_live_choices() {
    for change in ["unchanged", "saved", "live"] {
        let _home = Home::new();
        let label = saved(Kind::OpenAi, "prepared-startup", "offline-prepared");
        let mut session = crate::session::Session::create(None, None);
        session.set_canary("self-dev");
        session.save_prepared().unwrap();
        let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
        let input = input(vec![label], Some(session.id.clone()));
        let receipt = capture(&request(&input, false), &sessions).unwrap();
        if change == "saved" {
            session.model = Some("later-saved-choice".into());
            session.save_prepared().unwrap();
        }
        let mut resumed = agent();
        resumed.restore_session(&session.id).unwrap();
        let _bound = bind(receipt.clone(), &input, "prepared", &session.id).await;
        if change == "live" {
            resumed.set_model("later-live-choice").unwrap();
        }
        let result = apply(&receipt, "prepared", &mut resumed);
        if change == "unchanged" {
            result.unwrap();
        } else {
            assert!(
                result.is_err(),
                "startup must refuse the later {change} choice"
            );
            assert!(resumed.session_for_split().account_pins.is_empty());
            assert_eq!(resumed.provider_model(), format!("later-{change}-choice"));
        }
    }
}

#[tokio::test]
async fn startup_rejects_relogin_at_the_same_saved_label_and_workspace() {
    let _home = Home::new();
    let label = saved(
        Kind::OpenAi,
        "openai-startup-workspace",
        "offline-original-workspace",
    );
    let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
    let input = input(vec![label.clone()], None);
    let receipt = capture(&request(&input, false), &sessions).unwrap();
    let original = receipt.captured.as_ref().unwrap().pins[Kind::OpenAi.key()].clone();
    let mut agent = agent();
    let session = agent.session_id().to_string();
    let _bound = bind(receipt.clone(), &input, "workspace-relogin", &session).await;
    let mut replacement = auth::codex::load_auth_file()
        .unwrap()
        .openai_accounts
        .into_iter()
        .find(|row| row.label == label)
        .unwrap();
    replacement.record_id = None;
    replacement.access_token = "offline-new-login-access".into();
    replacement.refresh_token = "offline-new-login-refresh".into();
    auth::codex::upsert_account(replacement).unwrap();
    let current = auth::account_pins::openai_pin(&label).unwrap();
    assert_ne!(original.record_id, current.record_id);
    assert_eq!(
        original.identity, current.identity,
        "the workspace is deliberately unchanged"
    );
    let before = SavedChoice::of(agent.session_for_split());
    let result = apply(&receipt, "workspace-relogin", &mut agent);
    assert!(
        result.is_err(),
        "startup must reject a replacement saved record: {result:?}"
    );
    assert!(receipt.state.lock().unwrap().applied.is_none());
    assert!(SavedChoice::of(agent.session_for_split()) == before);
    assert!(agent.session_for_split().account_pins.is_empty());
    assert!(agent.provider_handle().account_pin(Kind::OpenAi).is_none());
    assert_eq!(
        agent.provider_handle().credential_mode(),
        CredentialMode::ApiKey
    );
    // Identity-only migration remains available only for legacy pins.
    let legacy = AccountPin {
        record_id: None,
        ..original
    };
    assert_eq!(auth::account_pins::resolve_openai(&legacy).unwrap(), label);
}

#[tokio::test]
async fn queued_startup_cannot_undo_inactive_or_api_retained_pin_removal() {
    for target in Kind::ALL {
        for (active, api) in [
            (target, true),
            (
                if target == Kind::OpenAi {
                    Kind::Claude
                } else {
                    Kind::OpenAi
                },
                false,
            ),
        ] {
            let _home = Home::new();
            let label = saved(
                target,
                &format!("{}-startup-removed", target.key()),
                "offline-unpin-target",
            );
            let other = if target == Kind::OpenAi {
                Kind::Claude
            } else {
                Kind::OpenAi
            };
            let other_label = saved(
                other,
                &format!("{}-startup-keep", other.key()),
                "offline-unpin-other",
            );
            let pins = account_selectors::resolve(&[label.clone(), other_label]).unwrap();
            let provider = Arc::new(Api {
                family: active,
                oauth: !api,
                pins: StdMutex::new(pins.clone()),
                model: StdMutex::new("initial".into()),
            });
            let mut session = crate::session::Session::create(None, None);
            session.account_pins = pins.clone();
            session.provider_session_id = Some("keep-live-conversation".into());
            session.route_api_method = Some(if api {
                "openai-api".into()
            } else {
                format!("{}-oauth@{}", active.key(), pins[active.key()].label)
            });
            let agent = Arc::new(Mutex::new(Agent::new_with_session(
                provider.clone(),
                Registry::empty(),
                session,
                None,
            )));
            let session_id = agent.lock().await.session_id().to_string();
            let sessions = Arc::new(crate::server::session_manager::SessionManager::new());
            sessions
                .register_new(session_id.clone(), agent.clone())
                .await
                .unwrap();
            let mut held = agent.clone().lock_owned().await;
            let conversation = held.session_for_split().provider_session_id.clone();
            assert!(conversation.is_some());
            let before_revision = held.server_turn_observer().user_choice_revision();
            let before_model_generation = held.provider_model_selection_generation();
            let mut input = input(vec![label], Some(session_id.clone()));
            input.model = None;
            let receipt = capture(&request(&input, false), &sessions).unwrap();
            let prepared = bind(receipt.clone(), &input, "pending-unpin", &session_id).await;
            let (tx, mut rx) = mpsc::unbounded_channel();
            let frame = Request::RuntimeCommand {
                id: 71,
                command: "ssh_account".into(),
                args: vec!["startup-apply".into(), input.attempt.clone()],
            };
            assert!(apply_request(&frame, &prepared, &agent, "pending-unpin", &tx).await);
            assert!(rx.try_recv().is_err());
            let (reset, warning) = held.unpin_saved_account(target).unwrap();
            assert!(!reset);
            assert!(warning.is_none());
            let unpin_revision = held.server_turn_observer().user_choice_revision();
            assert_eq!(
                held.provider_model_selection_generation(),
                before_model_generation
            );
            assert_eq!(held.session_for_split().provider_session_id, conversation);
            assert!(
                !held
                    .session_for_split()
                    .account_pins
                    .contains_key(target.key())
            );
            assert!(provider.account_pin(target).is_none());
            drop(held);
            let held = agent.lock().await;
            let event = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(event, ServerEvent::Error { id: 71, .. }),
                "queued startup must refuse a later unpin: {event:?}"
            );
            assert!(
                !held
                    .session_for_split()
                    .account_pins
                    .contains_key(target.key())
            );
            assert!(provider.account_pin(target).is_none());
            assert_eq!(held.session_for_split().provider_session_id, conversation);
            assert_eq!(
                held.session_for_split().account_pins[other.key()],
                pins[other.key()]
            );
            assert_eq!(unpin_revision, before_revision + 1);
            assert!(receipt.state.lock().unwrap().applied.is_none());
            assert!(
                !crate::session::Session::load(&session_id)
                    .unwrap()
                    .account_pins
                    .contains_key(target.key())
            );
            // Repeating a successful no-op must not invent another selection.
            let revision = held.server_turn_observer().user_choice_revision();
            drop(held);
            agent.lock().await.unpin_saved_account(target).unwrap();
            assert_eq!(
                agent
                    .lock()
                    .await
                    .server_turn_observer()
                    .user_choice_revision(),
                revision
            );
        }
    }
}
