//! Login flows for configured servers, legacy discovery and callback checks.
//! Hook as a child of oauth_tests.rs.
use super::*;

/// Login for one configured server, returning the authorization URL used.
async fn do_server_login(
    fixture: &Fixture,
    server: &str,
    options: &LoginOptions,
) -> Result<url::Url> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let resource = fixture.resource();
    let login = login_for(
        Target::server(server, &resource),
        options,
        BrowserMode::Print,
        move |auth_url| {
            let auth_url = auth_url.to_string();
            tokio::spawn(async move {
                let result = browser_login(auth_url.clone(), false).await;
                let _ = sender.send(result.map(|()| auth_url));
            });
        },
    );
    tokio::time::timeout(Duration::from_secs(10), login).await??;
    Ok(url::Url::parse(&receiver.await??)?)
}

fn query(url: &url::Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

#[test]
fn parent_resource_coverage_is_same_origin_and_segment_bounded() {
    for (granted, requested) in [
        ("https://mcp.slack.com", "https://mcp.slack.com/mcp"),
        ("https://mcp.slack.com/", "https://mcp.slack.com/mcp"),
        ("https://a.example/v1", "https://a.example/v1/mcp"),
        ("https://a.example/mcp", "https://a.example/mcp/"),
    ] {
        assert!(resource_covers(granted, requested), "{granted} {requested}");
    }
    for (granted, requested) in [
        ("https://a.example/mc", "https://a.example/mcp"),
        ("https://a.example/mcp", "https://a.example"),
        ("https://a.example", "https://b.example/mcp"),
        ("http://a.example", "https://a.example/mcp"),
        ("https://a.example:8443", "https://a.example/mcp"),
        ("bad", "https://a.example/mcp"),
    ] {
        assert!(
            !resource_covers(granted, requested),
            "{granted} {requested}"
        );
    }
}

#[test]
fn server_targets_use_own_key_then_legacy_url_key() {
    let url = "https://user:secret@mcp.example/v1/mcp/?token=x";
    assert_eq!(Target::url(url).keys(), vec!["https://mcp.example/v1/mcp"]);
    assert_eq!(
        Target::server("site-a", url).keys(),
        vec![
            "https://mcp.example/v1/mcp#server=site-a",
            "https://mcp.example/v1/mcp",
        ]
    );
}

#[test]
fn slack_user_token_type_is_accepted_as_bearer() {
    let mut entry = StoredOAuth::default();
    let token = serde_json::from_value(json!({"access_token":"xoxp-1", "token_type":"user"}));
    apply_token(&mut entry, token.unwrap()).unwrap();
    assert_eq!(entry.access_token.as_deref(), Some("xoxp-1"));
}

#[test]
fn login_options_read_claude_code_oauth_config() {
    let config: crate::mcp::McpServerConfig = serde_json::from_value(json!({
        "type": "http",
        "url": "https://mcp.slack.com/mcp",
        "oauth": {"clientId": " 1601185624273.8899143856786 ", "callbackPort": 3118}
    }))
    .unwrap();
    let options = LoginOptions::from_config(config.oauth.as_ref());
    assert_eq!(
        options.client_id.as_deref(),
        Some("1601185624273.8899143856786")
    );
    assert_eq!(options.callback_port, Some(3118));
    let empty = crate::mcp::McpOAuthConfig {
        client_id: Some(" ".into()),
        callback_port: Some(0),
    };
    let options = LoginOptions::from_config(Some(&empty));
    assert!(options.client_id.is_none() && options.callback_port.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_server_without_resource_metadata_logs_in_against_origin() {
    let _sandbox = Sandbox::new();
    let fixture = Fixture::new(Options {
        legacy: true,
        ..Default::default()
    })
    .await;
    let auth_url = do_server_login(&fixture, "site-a", &LoginOptions::default())
        .await
        .unwrap();
    assert_eq!(query(&auth_url, "resource"), None);
    assert_eq!(query(&auth_url, "scope"), None);
    let state = fixture.state.lock().unwrap();
    let paths = state
        .requests
        .iter()
        .map(|(_, target, _)| target.as_str())
        .collect::<Vec<_>>();
    let expected = [
        "/mcp",
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-authorization-server",
        "/register",
    ];
    assert_eq!(&paths[..expected.len()], &expected);
    drop(state);
    let resource = fixture.resource();
    let entry = stored_for(Target::server("site-a", &resource)).unwrap();
    assert!(entry.legacy_auth);
    // Refresh also omits `resource`, which the fixture asserts.
    assert_eq!(
        token_after_unauthorized_for(Target::server("site-a", &resource), Some("access-0"))
            .await
            .unwrap()
            .as_deref(),
        Some("access-1")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn legacy_fallback_rejects_foreign_issuer_and_advertised_missing_metadata() {
    let _sandbox = Sandbox::new();
    let fixture = Fixture::new(Options {
        legacy: true,
        wrong_issuer: true,
        ..Default::default()
    })
    .await;
    assert!(discover(&fixture.resource()).await.is_err());
    // No metadata of either kind: a clear error, never guessed endpoints.
    let fixture = Fixture::new(Options {
        no_challenge: true,
        no_metadata: true,
        ..Default::default()
    })
    .await;
    let error = discover(&fixture.resource()).await.err().unwrap();
    assert!(format!("{error:#}").contains("neither OAuth protected-resource"));
    assert!(
        !fixture
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(_, target, _)| target == "/register")
    );
    // A server that advertises resource_metadata must serve it: no fallback.
    let fixture = Fixture::new(Options {
        no_metadata: true,
        ..Default::default()
    })
    .await;
    let error = discover(&fixture.resource()).await.err().unwrap();
    assert!(format!("{error:#}").contains("protected-resource metadata"));
    assert!(
        !fixture
            .state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(_, target, _)| target == "/.well-known/oauth-authorization-server")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn servers_sharing_a_url_keep_separate_credentials() {
    let _sandbox = Sandbox::new();
    let fixture = Fixture::new(Options {
        legacy: true,
        ..Default::default()
    })
    .await;
    let resource = fixture.resource();
    // A credential stored under the bare URL by an older version.
    seed(&resource, fixture.entry(false));
    let site_a = Target::server("site-a", &resource);
    let site_b = Target::server("site-b", &resource);
    assert_eq!(
        access_token_for(site_b).await.unwrap().as_deref(),
        Some("access-0"),
        "servers fall back to the legacy shared entry"
    );
    do_server_login(&fixture, "site-a", &LoginOptions::default())
        .await
        .unwrap();
    do_server_login(&fixture, "site-b", &LoginOptions::default())
        .await
        .unwrap();
    let token_a = access_token_for(site_a).await.unwrap();
    let token_b = access_token_for(site_b).await.unwrap();
    assert_eq!(token_a.as_deref(), Some("access-0"));
    assert_eq!(token_b.as_deref(), Some("access-0-2"));
    assert!(logout_for(site_a).unwrap());
    assert_eq!(access_token_for(site_a).await.unwrap(), None);
    assert!(
        stored(&resource).is_none(),
        "server logout clears the shared fallback too"
    );
    assert_eq!(
        access_token_for(site_b).await.unwrap().as_deref(),
        Some("access-0-2")
    );
    assert!(status_for(site_b).unwrap().logged_in);
}

#[tokio::test(flavor = "current_thread")]
async fn configured_client_skips_registration_and_parent_resource_is_accepted() {
    let _sandbox = Sandbox::new();
    let fixture = Fixture::new(Options {
        parent_resource: true,
        no_registration: true,
        user_token_type: true,
        ..Default::default()
    })
    .await;
    // Without a configured client the server cannot be used.
    let error = login_for(
        Target::server("slack", &fixture.resource()),
        &LoginOptions::default(),
        BrowserMode::Print,
        |_| panic!("no authorization URL without a client"),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("oauth.clientId"));
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    };
    let options = LoginOptions {
        client_id: Some("test-public-client".into()),
        callback_port: Some(port),
    };
    let auth_url = do_server_login(&fixture, "slack", &options).await.unwrap();
    assert_eq!(
        query(&auth_url, "redirect_uri"),
        Some(format!("http://localhost:{port}/callback"))
    );
    assert_eq!(query(&auth_url, "resource"), Some(fixture.origin.clone()));
    let resource = fixture.resource();
    let entry = stored_for(Target::server("slack", &resource)).unwrap();
    assert_eq!(entry.resource, Some(fixture.origin.clone()));
    assert!(!entry.legacy_auth);
    assert_eq!(
        token_after_unauthorized_for(Target::server("slack", &resource), Some("access-0"))
            .await
            .unwrap()
            .as_deref(),
        Some("access-1")
    );
}

fn metadata() -> AuthServerMetadata {
    serde_json::from_value(json!({
        "issuer":"https://auth.example", "authorization_endpoint":"https://auth.example/authorize",
        "token_endpoint":"https://auth.example/token", "code_challenge_methods_supported":["S256"]
    }))
    .unwrap()
}

#[test]
fn callback_checks_state_before_errors_and_exact_issuer() {
    let mut meta = metadata();
    assert_eq!(
        callback_result("/callback?error=TOP-SECRET&state=wrong", "state", &meta).unwrap(),
        None
    );
    assert_eq!(
        callback_result("/callback?error=TOP-SECRET", "state", &meta).unwrap(),
        None
    );
    for target in [
        "/wrong?code=a&state=state",
        "/callback?code=a&state=state&state=state",
        "/callback?code=a&code=b&state=state",
        "/callback?code=&state=state",
    ] {
        assert_eq!(callback_result(target, "state", &meta).unwrap(), None);
    }
    let error =
        callback_result("/callback?error=TOP-SECRET&state=state", "state", &meta).unwrap_err();
    assert!(!format!("{error:#}").contains("TOP-SECRET"));
    assert_eq!(
        callback_result("/callback?code=a&state=state", "state", &meta)
            .unwrap()
            .as_deref(),
        Some("a")
    );
    assert!(
        callback_result(
            "/callback?code=a&state=state&iss=https%3A%2F%2FAUTH.example",
            "state",
            &meta
        )
        .is_err()
    );
    meta.authorization_response_iss_parameter_supported = true;
    assert!(callback_result("/callback?code=a&state=state", "state", &meta).is_err());
    assert_eq!(
        callback_result(
            "/callback?code=a&state=state&iss=https%3A%2F%2Fauth.example",
            "state",
            &meta
        )
        .unwrap()
        .as_deref(),
        Some("a")
    );
}

#[test]
fn pkce_pair_is_random_s256() {
    let (verifier, challenge) = pkce_pair();
    assert_eq!(verifier.len(), 43);
    assert_eq!(
        challenge,
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
    );
    assert_ne!(verifier, pkce_pair().0);
}

#[test]
fn callback_accepts_issuer_with_trailing_slash() {
    let meta = metadata();
    assert_eq!(
        callback_result(
            "/callback?code=a&state=state&iss=https%3A%2F%2Fauth.example%2F",
            "state",
            &meta,
        )
        .unwrap()
        .as_deref(),
        Some("a")
    );
}

#[test]
fn callback_accepts_metadata_issuer_with_trailing_slash() {
    let mut meta = metadata();
    meta.issuer.push('/');
    assert_eq!(
        callback_result(
            "/callback?code=a&state=state&iss=https%3A%2F%2Fauth.example",
            "state",
            &meta,
        )
        .unwrap()
        .as_deref(),
        Some("a")
    );
}

#[test]
fn callback_rejects_different_issuer_path() {
    let meta = metadata();
    let error = callback_result(
        "/callback?code=a&state=state&iss=https%3A%2F%2Fauth.example%2Ftenant%2F",
        "state",
        &meta,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "OAuth callback issuer mismatch");
}

#[tokio::test(flavor = "current_thread")]
async fn server_login_supersedes_legacy_refresh_waiting_for_lock() {
    let _sandbox = Sandbox::new();
    let fixture = Fixture::new(Options::default()).await;
    let resource = fixture.resource();
    let mut legacy = fixture.entry(false);
    legacy.access_token = Some("previous-account".into());
    seed(&resource, legacy);
    let guard = lock_refresh(&store_path().unwrap(), &canonical_resource(&resource))
        .await
        .unwrap();
    let target = Target::server("site-a", &resource);
    let mut refresh = Box::pin(token_after_unauthorized_for(
        target,
        Some("previous-account"),
    ));
    assert!(futures::poll!(&mut refresh).is_pending());
    do_server_login(&fixture, "site-a", &LoginOptions::default())
        .await
        .unwrap();
    let current = stored_for(target).unwrap();
    drop(guard);
    let token = tokio::time::timeout(Duration::from_secs(2), refresh)
        .await
        .unwrap()
        .unwrap();
    assert!(token == current.access_token, "must use the new account");
    assert_eq!(fixture.state.lock().unwrap().refresh_count, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn server_login_supersedes_legacy_refresh_response() {
    let _sandbox = Sandbox::new();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let fixture = Fixture::new(Options {
        refresh_barrier: Some(barrier.clone()),
        ..Default::default()
    })
    .await;
    fixture.seed(true);
    let resource = fixture.resource();
    let target = Target::server("site-a", &resource);
    let mut refresh = Box::pin(access_token_for(target));
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            _ = barrier.wait() => (),
            _ = &mut refresh => panic!("refresh must await the token response"),
        }
    })
    .await
    .unwrap();
    do_server_login(&fixture, "site-a", &LoginOptions::default())
        .await
        .unwrap();
    let current = stored_for(target).unwrap();
    let (token, _) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(&mut refresh, barrier.wait())
    })
    .await
    .unwrap();
    assert!(
        token.unwrap() == current.access_token,
        "must use the new account"
    );
    assert!(
        stored_for(target).unwrap() == current,
        "must preserve new login"
    );
    assert_eq!(fixture.state.lock().unwrap().refresh_count, 1);
    let other = Target::server("site-b", &resource);
    let shared = stored_for(other).unwrap();
    assert!(
        shared.refresh_token.as_deref() == Some("refresh-1"),
        "must persist rotated shared credentials for other legacy consumers"
    );
    assert!(
        access_token_for(other).await.unwrap() == shared.access_token,
        "other consumers must reuse the refreshed shared account"
    );
    let (token, _) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            token_after_unauthorized_for(other, shared.access_token.as_deref()),
            async {
                barrier.wait().await;
                barrier.wait().await;
            }
        )
    })
    .await
    .unwrap();
    assert!(token.unwrap().as_deref() == Some("access-2"));
    assert_eq!(fixture.state.lock().unwrap().refresh_count, 2);
    assert!(stored_for(target).unwrap() == current);
}
