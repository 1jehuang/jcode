use super::*;

#[tokio::test]
async fn conversation_reset_waits_for_the_owned_response_chain_and_preserves_settings() {
    let provider = OpenAIProvider::new_browser_only();
    provider.set_session_id("rewind-fixture-session");
    *provider.oauth_account.write().unwrap() = Some("rewind-fixture-account".into());
    let model = provider.model();
    let credential = provider.credentials.read().await.access_token.clone();
    let mode = provider.credential_mode_snapshot();
    let (state, server) = test_persistent_ws_state().await;
    *provider.persistent_ws.lock().await = Some(state);
    let held = provider.persistent_ws.lock().await;

    let mut reset = Box::pin(provider.reset_conversation_state());
    assert!(
        futures::poll!(reset.as_mut()).is_pending(),
        "reset must wait for the real response-chain lock instead of skipping it"
    );
    drop(held);
    tokio::time::timeout(Duration::from_secs(2), reset)
        .await
        .unwrap()
        .unwrap();

    assert!(provider.persistent_ws.lock().await.is_none());
    assert_eq!(provider.model(), model);
    assert_eq!(provider.credentials.read().await.access_token, credential);
    assert_eq!(provider.credential_mode_snapshot(), mode);
    assert_eq!(
        provider.oauth_account_label().as_deref(),
        Some("rewind-fixture-account")
    );
    assert_eq!(
        &*provider.cache_session_id.read().unwrap(),
        "rewind-fixture-session"
    );
    server.abort();
    let _ = server.await;
}
