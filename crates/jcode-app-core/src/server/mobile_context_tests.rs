use super::*;
use crate::auth::{codex, test_sandbox::AuthTestSandbox};
use crate::message::{Message, ToolDefinition};
use crate::provider::EventStream;
use anyhow::Result;
use jcode_provider_core::ResolvedCredential::{ApiKey, Oauth};
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct Route {
    hosted: bool,
    credential: Option<ResolvedCredential>,
    served: Option<&'static str>,
    pinned: Option<&'static str>,
    executor: Option<&'static str>,
}

#[async_trait::async_trait]
impl Provider for Route {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        panic!("presence cannot start inference")
    }
    fn fork(&self) -> Arc<dyn Provider> {
        panic!("presence cannot use a connection fork")
    }
    fn name(&self) -> &str {
        if self.hosted { "serverless" } else { "openai" }
    }
    fn model(&self) -> String {
        "gpt-future".into()
    }
    fn execution_machine(&self) -> Option<String> {
        self.executor.map(str::to_owned)
    }
    fn serving_account_key(&self) -> Option<String> {
        self.served.map(str::to_owned)
    }
    fn active_route_api_method(&self) -> Option<String> {
        self.pinned.map(str::to_owned)
    }
    fn active_resolved_credential(&self) -> Option<ResolvedCredential> {
        self.credential
    }
    fn active_oauth_account_email(&self) -> Option<String> {
        assert!(!self.hosted && self.credential == Some(Oauth));
        Some("effective@example.test".into())
    }
}

fn context(route: Route) -> Value {
    let source = Source {
        id: "context-fixture".into(),
        provider: Some(Arc::new(route)),
        cwd: None,
        member_model: Some("stale".into()),
        member_provider: None,
    };
    serde_json::to_value(source.context("laptop")).unwrap()
}

#[test]
fn local_identity_is_only_the_effective_oauth_credential() {
    let route = Route {
        credential: Some(Oauth),
        ..Default::default()
    };
    assert_eq!(
        context(route.clone()),
        json!({"runtime":"local", "execution_machine":"laptop",
        "model":"gpt-future", "auth_method":"oauth", "account_masked_email":"e***e@example.test"})
    );
    for credential in [Some(ApiKey), None] {
        assert!(
            context(Route {
                credential,
                ..route.clone()
            })
            .get("account_masked_email")
            .is_none()
        );
    }
}

#[test]
fn hosted_receipt_beats_pin_and_never_uses_unrelated_active_login() -> Result<()> {
    let _sandbox = AuthTestSandbox::new()?;
    let account = |label: &str, email: &str| codex::OpenAiAccount {
        label: label.into(),
        email: Some(email.into()),
        access_token: "fixture".into(),
        refresh_token: "fixture".into(),
        id_token: None,
        account_id: None,
        expires_at: None,
    };
    codex::save_auth_file(&codex::JcodeOpenAiAuthFile {
        openai_accounts: vec![
            account("openai-1", "unrelated@example.test"),
            account("openai-2", "configured@example.test"),
            account("openai-3", "failover@example.test"),
        ],
        active_openai_account: Some("openai-1".into()),
    })?;
    let _keys = jcode_env::EnvVarGuard::set(
        crate::serverless_client::SERVERLESS_VAULT_KEYS_ENV,
        "openai:openai-2,openai:openai-3",
    );
    let mut route = Route {
        hosted: true,
        credential: Some(Oauth),
        pinned: Some("openai-oauth@openai-2"),
        ..Default::default()
    };
    assert_eq!(
        context(route.clone()),
        json!({"runtime":"serverless", "execution_machine":"laptop",
        "model":"gpt-future", "auth_method":"oauth", "account_masked_email":"c***d@example.test"})
    );
    route.executor = Some("jcode-cloud");
    route.served = Some("openai:openai-3");
    assert_eq!(
        context(route.clone()),
        json!({"runtime":"serverless", "execution_machine":"Jcode Cloud",
        "model":"gpt-future", "auth_method":"oauth", "account_masked_email":"f***r@example.test"})
    );
    for key in [
        "openai",
        "openai:openai-1",
        "claude:openai-2",
        "openai:missing",
    ] {
        route.served = Some(key);
        assert!(context(route.clone()).get("account_masked_email").is_none());
    }
    route.credential = Some(ApiKey);
    route.served = Some("openai-api");
    assert_eq!(
        context(route),
        json!({"runtime":"serverless", "execution_machine":"Jcode Cloud",
        "model":"gpt-future", "auth_method":"api_key"})
    );
    Ok(())
}

#[test]
fn repo_root_is_the_nearest_worktree() -> Result<()> {
    let root = tempfile::tempdir()?;
    let checkout = root.path().join("outer");
    let nested = checkout.join("nested");
    std::fs::create_dir_all(nested.join("src"))?;
    assert!(repo_root(Path::new("relative")).is_none());
    std::fs::create_dir(checkout.join(".git"))?;
    assert_eq!(repo_root(&nested.join("src")), Some(checkout.as_path()));
    std::fs::write(nested.join(".git"), "gitdir: /private/worktrees/nested")?;
    assert_eq!(repo_root(&nested.join("src")), Some(nested.as_path()));
    Ok(())
}

#[tokio::test]
async fn git_only_follows_this_computers_worktree_even_on_cache_hits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let checkout = root.path().join("project");
    let cwd = checkout.join("private/subdir");
    std::fs::create_dir_all(&cwd)?;
    assert!(
        jcode_env::command("git")
            .current_dir(&checkout)
            .env_clear()
            .env("PATH", jcode_env::var_os("PATH").unwrap())
            .args(["init", "-q", "-b", "topic/mobile"])
            .status()?
            .success()
    );
    std::fs::write(cwd.join("never-on-wire.txt"), "private text")?;
    let report = |route: Route| {
        let source = Source {
            id: "git-context-fixture".into(),
            provider: Some(Arc::new(route)),
            cwd: Some(cwd.clone()),
            member_model: None,
            member_provider: None,
        };
        serde_json::to_value(source.context("laptop")).unwrap()
    };
    // The first heartbeat never waits for a subprocess. Subsequent ones
    // can reuse the result, including the local reverse worker.
    assert!(report(Route::default()).get("git").is_none());
    let local = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let value = report(Route::default());
            if value.get("git").is_some() {
                break value;
            }
        }
    })
    .await?;
    assert_eq!(
        local,
        json!({"runtime":"local", "execution_machine":"laptop",
        "model":"gpt-future", "repo":"project", "git": {"branch":"topic/mobile",
        "changed":0, "untracked":1, "ahead":0, "behind":0}})
    );
    let mut hosted = Route {
        hosted: true,
        ..Default::default()
    };
    assert_eq!(report(hosted.clone())["git"], local["git"]);
    hosted.executor = Some("jcode-cloud");
    assert!(report(hosted).get("git").is_none());
    Ok(())
}
