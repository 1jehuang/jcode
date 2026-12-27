use super::*;

#[tokio::test]
async fn incompatible_session_upload_is_not_a_failed_inference() -> Result<()> {
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("upload-test"));
    let grant = signer.issue(&TenantId::remote("fixture")?, "anthropic", 60);
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().to_owned(),
        "unused".into(),
        signer,
        GatewayHandlers {
            turn_executor: Some(Arc::new(|_, _, _| panic!("unexpected turn dispatch"))),
            ..Default::default()
        },
    )
    .await?;
    let addr = gateway.addr();
    let token = Some(grant.expose());
    let body = r#"{"prompt":"hello","provider":"anthropic"}"#;
    let file = "/v1/sessions/probe";
    let turn = "/v1/sessions/probe/turn";
    let blob = r#"{"note":"opaque data"}"#;
    assert!(
        http_call(addr, "PUT", file, token, blob)
            .await
            .starts_with("HTTP/1.1 200")
    );
    for (path, request, message) in [
        (turn, "{}", "invalid turn json"),
        ("/v1/sessions/probe/scoped-turn", body, "missing tool scope"),
    ] {
        let response = http_call(addr, "POST", path, token, request).await;
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(response.ends_with(message));
    }
    assert!(turn_log::read(root.path(), "fixture", "probe").is_empty());
    let response = http_call(addr, "POST", turn, token, body).await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(response.contains("new session"));
    assert!(!response.contains("opaque data") && !response.contains("missing field"));
    assert!(
        http_call(addr, "GET", file, token, "")
            .await
            .ends_with(blob)
    );
    assert!(
        !root
            .path()
            .join("tenants/fixture/sessions/probe.checkpoint.json")
            .exists()
    );

    // A fresh native request reads the file before accepting the SSE stream.
    let native = "/v1/sessions/session_upload";
    assert!(
        http_call(addr, "PUT", native, token, "{}")
            .await
            .starts_with("HTTP/1.1 200")
    );
    let response = http_call_with_headers(
        addr,
        "POST",
        &format!("{native}/turn"),
        token,
        body,
        &format!(
            "{STREAM_TURN_HEADER}: 1\r\n{TURN_ID_HEADER}: {}\r\n",
            uuid::Uuid::new_v4()
        ),
    )
    .await;
    assert!(
        response.starts_with("HTTP/1.1 409") && response.contains("new session"),
        "{response}"
    );
    assert!(turn_log::read(root.path(), "fixture", "session_upload").is_empty());
    Ok(())
}
