//! The gateway formats the actual 409. A direct client string fixture would
//! not catch drift between vault preconditions and desktop continuity.
use super::*;
use crate::{agent::Agent, tool::Registry};
use jcode_env::EnvVarGuard;
use jcode_serverless::auth_proxy::TenantGrantSigner;
use jcode_serverless::gateway::{
    GatewayHandlers, LiveVaultSync, ServerlessGateway, TurnResult, VaultRouteError,
};
use jcode_serverless::{SecretString, TenantId};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn only_the_complete_unobserved_native_account_conflict_can_retire_a_witness() {
    use jcode_provider_core::recovery::{
        HOSTED_ACCOUNT_COOLDOWN, HOSTED_LOGIN_REJECTED, HOSTED_POOL_UNAVAILABLE,
    };
    let prefix = "turn execution or persistence failed: ";
    for reason in [HOSTED_ACCOUNT_COOLDOWN, HOSTED_POOL_UNAVAILABLE] {
        let body = format!("{prefix}{reason}");
        let conflict = StatusCode::CONFLICT;
        assert_eq!(
            rejection(conflict, &body, false, true),
            Some(Rejection::BeforeWork)
        );
        assert_eq!(rejection(conflict, &body, true, true), None);
        assert_eq!(rejection(conflict, &body, false, false), None);
        assert_eq!(rejection(StatusCode::BAD_GATEWAY, &body, false, true), None);
        for other in [
            format!("{prefix}hosted turn not replayable: {reason}"),
            format!("{prefix}hosted turn outcome unknown: {reason}"),
            format!("{prefix}upstream: {reason}"),
            format!("{body}\nadditional cause"),
            format!("{prefix}{HOSTED_LOGIN_REJECTED}"),
        ] {
            assert_eq!(rejection(conflict, &other, false, true), None);
        }
    }
}

#[tokio::test]
async fn cooldown_does_not_block_the_next_desktop_message() -> Result<()> {
    verify_refusal(VaultRouteError::CoolingDown, Gate::BeforeWork).await
}

#[tokio::test]
async fn unavailable_pool_does_not_block_the_next_desktop_message() -> Result<()> {
    verify_refusal(VaultRouteError::PoolUnavailable, Gate::BeforeWork).await
}

#[tokio::test]
async fn account_gate_after_dispatch_preserves_the_pending_turn() -> Result<()> {
    verify_refusal(VaultRouteError::CoolingDown, Gate::AfterDispatch).await?;
    verify_refusal(VaultRouteError::PoolUnavailable, Gate::AfterDispatch).await
}

#[tokio::test]
async fn account_gate_without_continuity_support_is_not_proof() -> Result<()> {
    verify_refusal(VaultRouteError::CoolingDown, Gate::Legacy).await?;
    verify_refusal(VaultRouteError::PoolUnavailable, Gate::Legacy).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gate {
    BeforeWork,
    AfterDispatch,
    Legacy,
}

async fn verify_refusal(reason: VaultRouteError, gate: Gate) -> Result<()> {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("account-test"));
    let tenant = TenantId::remote("blocked-account")?;
    let grant = signer.issue(&tenant, "anthropic", 60);
    let attempts = Arc::new(AtomicUsize::new(0));
    let calls = attempts.clone();
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        storage.path().into(),
        "http://127.0.0.1:1".into(),
        signer,
        GatewayHandlers {
            // Like production, advertise native continuity only with account
            // verification and a mobile model catalog. This test uses neither.
            account_verifier: Some(Arc::new(|_| panic!("unexpected account lookup"))),
            mobile_models: if gate == Gate::Legacy {
                None
            } else {
                Some(|_| vec![])
            },
            worker_attach: Some(Arc::new(|_, _, mut socket, _, _, _, _| {
                Box::pin(async move {
                    let _ = socket.read_u8().await;
                })
            })),
            turn_executor: Some(Arc::new(move |_, _, req| {
                let attempt = calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if req.prompt == "new user input" && attempt == 1 {
                        return Ok(TurnResult {
                            response: "new reply".into(),
                            context: None,
                            served_account: None,
                            usage: None,
                        });
                    }
                    assert_eq!(req.prompt, "once");
                    if gate == Gate::AfterDispatch {
                        // Can precede the first visible tool or text frame.
                        LiveVaultSync::capture().worker_dispatched();
                    }
                    Err(reason.into())
                })
            })),
            ..Default::default()
        },
    )
    .await?;
    let url = format!("http://{}", gateway.addr());
    let _url = EnvVarGuard::set(SERVERLESS_URL_ENV, &url);
    let _grant = EnvVarGuard::set(SERVERLESS_GRANT_ENV, grant.expose());
    let _tenant = EnvVarGuard::set(SERVERLESS_TENANT_ENV, tenant.as_key());
    let _provider = EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "anthropic");
    let _runtime = EnvVarGuard::set("JCODE_RUNTIME_DIR", home.root().join("runtime"));
    let _mobile = EnvVarGuard::remove(mobile_relay::READ_ONLY);
    let _execution = EnvVarGuard::remove("JCODE_MOBILE_EXECUTION");
    let provider = ServerlessGatewayProvider {
        inference: None,
        gateway_url: url,
        grant: grant.expose().into(),
        grant_lifecycle: None,
        selection: std::sync::Mutex::new(exact_route::Selection::new("anthropic".into())),
        serving: Default::default(),
        interrupts: Default::default(),
        execution: exec_worker::ExecutionWorker::new(home.root().to_owned()),
    };
    let mut agent = Agent::new(Arc::new(provider), Registry::empty());
    let deadline = Duration::from_secs(8);
    let error = tokio::time::timeout(deadline, agent.run_once_capture("once"))
        .await?
        .unwrap_err();
    let detail = format!("{error:#}");
    assert!(detail.contains("409 Conflict"), "{detail}");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(!is_missing_vault_account(&error));
    assert!(!jcode_provider_core::classify_failover_error_message(&detail).should_failover());
    let blocked = pending_turn_id(agent.session_id()).is_some();
    if gate != Gate::BeforeWork {
        assert!(blocked && agent.claim_server_turn().is_err(), "{detail}");
        let marker = if gate == Gate::AfterDispatch {
            jcode_provider_core::recovery::HOSTED_NO_REPLAY
        } else {
            jcode_provider_core::recovery::HOSTED_UNKNOWN
        };
        assert!(detail.contains(marker), "{detail}");
    } else {
        assert!(
            detail.contains("/account") && detail.contains("/model"),
            "{detail}"
        );
        assert!(!blocked, "{detail}");
        assert!(!detail.contains(jcode_provider_core::recovery::HOSTED_UNKNOWN));
        let next =
            tokio::time::timeout(deadline, agent.run_once_capture("new user input")).await??;
        assert_eq!(next, "new reply");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(pending_turn_id(agent.session_id()).is_none());
    }
    Ok(())
}
