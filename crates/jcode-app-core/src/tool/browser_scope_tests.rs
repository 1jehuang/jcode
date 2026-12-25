use super::*;

#[test]
fn macos_bridge_page_commands_require_tab_scope() {
    for action in [
        "navigate",
        "getContent",
        "getInteractables",
        "evaluate",
        "click",
        "type",
        "fillForm",
        "waitFor",
        "scroll",
        "listFrames",
        "setActiveTab",
    ] {
        for id in [1, i32::MAX] {
            assert!(require_safe_macos_bridge_command(action, &json!({"tabId":id})).is_ok());
        }
        for params in [json!({}), json!({"windowId":123}), json!({"tab_id":123})] {
            assert!(
                require_safe_macos_bridge_command(action, &params).is_err(),
                "{action}: {params}"
            );
        }
    }
}

#[test]
fn macos_bridge_rejects_raw_upload_even_with_tab_scope() {
    let input: BrowserInput = serde_json::from_value(json!({
        "action":"provider_command", "provider_action":"uploadFile",
        "params":{"tabId":123,"windowId":456,"path":"/nonexistent-audit-upload","selector":"input"}
    }))
    .unwrap();
    let (action, params, _) = bridge_request(&input.action, &input).unwrap();
    assert!(require_safe_macos_bridge_command(&action, &params).is_err());
}

#[test]
fn macos_bridge_denies_capture_even_with_explicit_tab() {
    for action in ["screenshot", "uploadFile"] {
        assert!(macos_bridge_params_json(action, json!({"tabId":123})).is_err());
    }
}

#[test]
fn macos_bridge_serializes_creation_without_implicit_content() {
    for params in [
        Value::Null,
        json!({}),
        json!({"returnContent":true}),
        json!({"returnContent":false}),
    ] {
        let outgoing: Value =
            serde_json::from_str(&macos_bridge_params_json("newSession", params).unwrap()).unwrap();
        assert_eq!(outgoing["returnContent"], false);
    }
    let params = json!({"tabId":123,"format":"text"});
    let outgoing: Value =
        serde_json::from_str(&macos_bridge_params_json("getContent", params.clone()).unwrap())
            .unwrap();
    assert_eq!(outgoing, params);
}

#[test]
fn macos_bridge_serialization_rejects_malformed_and_nested_creators() {
    for action in ["newSession", "newWindow"] {
        for params in [
            json!([]),
            json!(""),
            json!(false),
            json!(1),
            json!({"commands":[]}),
            json!({"params":{"action":"getContent"}}),
            json!({"fork":null}),
            json!({"url":{"command":"getContent"}}),
            json!({"returnContent":[]}),
            json!({"batch":[]}),
        ] {
            assert!(macos_bridge_params_json(action, params).is_err());
        }
    }
}

#[test]
fn macos_bridge_metadata_rejects_nested_and_unknown_options() {
    for action in ["listTabs", "getActiveTab"] {
        for params in [
            json!({"commands":[]}),
            json!({"params":{"tabId":123}}),
            json!({"retarget":123}),
            json!({"fork":null}),
            json!({"url":"about:blank"}),
        ] {
            assert!(macos_bridge_params_json(action, params).is_err());
        }
        for params in [Value::Null, json!({}), json!({"tabId":123,"windowId":456})] {
            assert!(macos_bridge_params_json(action, params).is_ok());
        }
    }
}

#[test]
fn macos_bridge_rejects_malformed_ids() {
    for value in [
        json!(-2),
        json!(-1),
        json!(0),
        Value::Null,
        json!("123"),
        json!(1.5),
        json!(true),
        json!([]),
        json!({}),
        json!(i64::MAX),
    ] {
        for action in ["getContent", "click"] {
            assert!(require_safe_macos_bridge_command(action, &json!({"tabId":value})).is_err());
            assert!(
                require_safe_macos_bridge_command(action, &json!({"tabId":123,"windowId":value}))
                    .is_err()
            );
        }
    }
}

#[test]
fn macos_bridge_allows_only_known_creation_and_metadata_without_tab_scope() {
    for action in ["newSession", "newWindow", "listTabs", "getActiveTab"] {
        assert!(require_safe_macos_bridge_command(action, &json!({})).is_ok());
    }
}

#[test]
fn macos_bridge_rejects_composites_unknown_commands_and_fork_even_with_tab_scope() {
    for action in [
        "batch",
        "executeBatch",
        "parallel",
        "fork",
        "scout",
        "unknownRawCommand",
        "closeTab",
    ] {
        assert!(
            require_safe_macos_bridge_command(action, &json!({"tabId":123,"commands":[]})).is_err()
        );
    }
    for action in [
        "getContent",
        "click",
        "newSession",
        "newWindow",
        "listTabs",
        "getActiveTab",
    ] {
        for fork in [json!("other"), json!(false), Value::Null] {
            assert!(
                require_safe_macos_bridge_command(action, &json!({"tabId":123,"fork":fork}))
                    .is_err()
            );
        }
        for params in [Value::Null, json!([]), json!("invalid")] {
            assert!(require_safe_macos_bridge_command(action, &params).is_err());
        }
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_bridge_public_tool_denies_before_dispatch_despite_live_session() {
    use std::os::unix::net::UnixListener;
    let _guard = jcode_base::storage::lock_test_env();
    struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => jcode_base::env::set_var(key, value),
                    None => jcode_base::env::remove_var(key),
                }
            }
        }
    }
    let _restore = RestoreEnv(
        [
            "XDG_RUNTIME_DIR",
            "BROWSER_SESSION",
            "JCODE_BROWSER_HANDOFF",
        ]
        .into_iter()
        .map(|key| (key, jcode_env::var_os(key)))
        .collect(),
    );
    jcode_base::env::set_var("JCODE_BROWSER_HANDOFF", "1");
    let temp = tempfile::Builder::new()
        .prefix("jcode-tab-guard-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = temp
        .path()
        .join("browser-session-guard-firefox-target-v4.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::fs::write(
        temp.path()
            .join("browser-session-guard-firefox-target-v4.pid"),
        std::process::id().to_string(),
    )
    .unwrap();
    jcode_base::env::set_var("XDG_RUNTIME_DIR", temp.path());
    jcode_base::env::set_var("BROWSER_SESSION", "guard-firefox-target-v4");
    for request in [
        json!({"action":"get_content"}),
        json!({"action":"get_content","window_id":123}),
        json!({"action":"provider_command","provider_action":"getContent","params":{"tabId":0}}),
        json!({"action":"provider_command","provider_action":"batch","params":{"tabId":123}}),
        json!({"action":"provider_command","provider_action":"getContent","params":[]}),
        json!({"action":"provider_command","provider_action":"listTabs","params":{"commands":[]}}),
        json!({"action":"provider_command","provider_action":"getActiveTab","params":{"params":{"tabId":123}}}),
        json!({"action":"provider_command","provider_action":"getContent","params":{"tabId":123,"fork":null}}),
        json!({"action":"handoff","window_id":123}),
        json!({"action":"handoff","tab_id":123,"window_id":-1}),
        json!({"action":"handoff","tab_id":123,"window_id":i64::MAX}),
    ] {
        let mut request = request;
        request["browser"] = json!("firefox");
        let ctx = ToolContext {
            session_id: "guard".into(),
            message_id: "m".into(),
            tool_call_id: "t".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::Direct,
        };
        let error = BrowserTool::new().execute(request, ctx).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Refusing unscoped or unsupported macOS browser action"),
            "{error}"
        );
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn missing_managed_session_allows_only_metadata_creation_or_concrete_scope() {
    for action in ["newSession", "listTabs"] {
        assert!(require_safe_bridge_session_fallback(action, &json!({})).is_ok());
    }
    for action in [
        "evaluate",
        "click",
        "navigate",
        "getContent",
        "uploadFile",
        "getInteractables",
        "fillForm",
        "waitFor",
        "scroll",
        "screenshot",
        "listFrames",
        "getActiveTab",
        "setActiveTab",
    ] {
        assert!(
            require_safe_bridge_session_fallback(action, &json!({"tabId":123})).is_ok(),
            "{action}"
        );
        assert!(
            require_safe_bridge_session_fallback(action, &json!({"windowId":456})).is_ok(),
            "{action}"
        );
        let error = require_safe_bridge_session_fallback(action, &json!({})).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Refusing unscoped browser action"),
            "{action}: {error}"
        );
    }
}

#[test]
fn missing_managed_session_rejects_current_sentinels_and_malformed_scope() {
    for value in [
        json!(-2),
        json!(-1),
        json!(0),
        Value::Null,
        json!("123"),
        json!(1.5),
        json!(true),
        json!(i64::MAX),
    ] {
        for key in ["tabId", "windowId"] {
            let params = json!({(key):value.clone()});
            assert!(
                require_safe_bridge_session_fallback("getContent", &params).is_err(),
                "{params}"
            );
            assert!(
                require_safe_bridge_session_fallback("click", &params).is_err(),
                "{params}"
            );
        }
    }
    // Snake-case raw params are not the bridge's actual target fields.
    assert!(require_safe_bridge_session_fallback("evaluate", &json!({"tab_id":123})).is_err());
    assert!(require_safe_bridge_session_fallback("navigate", &json!({"newTab":true})).is_err());
    assert!(
        require_safe_bridge_session_fallback("click", &json!({"tabId":-1,"windowId":123})).is_err()
    );
    assert!(
        require_safe_bridge_session_fallback("getContent", &json!({"tabId":123,"windowId":-2}))
            .is_err()
    );
}

#[test]
fn missing_managed_session_rejects_composite_unknown_and_fork_routed_commands() {
    let batch = json!({"tabId":123,"commands":[{"action":"click","params":{"selector":"#x"}}]});
    for action in [
        "batch",
        "executeBatch",
        "parallel",
        "fork",
        "scout",
        "unknownRawCommand",
        "closeTab",
    ] {
        assert!(
            require_safe_bridge_session_fallback(action, &batch).is_err(),
            "{action}"
        );
    }
    for fork in [json!("other"), json!("unknown"), Value::Null] {
        for action in ["click", "evaluate", "getContent", "listTabs", "newSession"] {
            assert!(
                require_safe_bridge_session_fallback(action, &json!({"tabId":123,"fork":fork}))
                    .is_err(),
                "{action}"
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires approved Chrome or Firefox native bridge; creates two fresh loopback fixture tabs, leaves them open"]
async fn live_macos_bridge_explicit_tab_ignores_selected_decoy() -> Result<()> {
    use anyhow::{Context, ensure};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let browser = jcode_env::var("JCODE_BROWSER_LIVE_BROWSER")?;
    ensure!(
        matches!(browser.as_str(), "chrome" | "firefox"),
        "Only Chrome and Firefox are approved"
    );
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos()
        .to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/", listener.local_addr()?);
    let receipt = nonce.clone();
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0u8; 4096];
            if !matches!(tokio::time::timeout(Duration::from_secs(2), stream.read(&mut request)).await, Ok(Ok(n)) if n > 0)
            {
                continue;
            }
            let path = String::from_utf8_lossy(&request)
                .split_whitespace()
                .nth(1)
                .unwrap_or("/")
                .to_string();
            let body = format!(
                "<!doctype html><title>{receipt}</title><p>{receipt}{path}</p><input id='owned' autocomplete='off'>"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    struct StopServer(tokio::task::JoinHandle<()>);
    impl Drop for StopServer {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _server = StopServer(server);
    let ctx = ToolContext {
        session_id: format!("owned-decoy-{nonce}"),
        message_id: "m".into(),
        tool_call_id: "t".into(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::Direct,
    };
    async fn call(browser: &str, ctx: &ToolContext, mut input: Value) -> Result<Value> {
        input["browser"] = json!(browser);
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            BrowserTool::new().execute(input, ctx.clone()),
        )
        .await??;
        let metadata = output.metadata.context("missing native metadata")?;
        Ok(metadata.get("result").unwrap_or(&metadata).clone())
    }
    let mut ids = Vec::new();
    for role in ["first", "decoy"] {
        let url = format!("{base}{nonce}/{role}");
        let created = call(&browser, &ctx, json!({"action":"provider_command","provider_action":"newSession","params":{"url":url,"returnContent":true}})).await?;
        ensure!(
            created.get("content").is_none()
                && created.get("text").is_none()
                && created.get("html").is_none(),
            "creator returned implicit page content: {created}"
        );
        let id = created["tabId"]
            .as_i64()
            .context("creator omitted concrete tabId")?;
        ensure!(id > 0 && id <= i32::MAX as i64, "invalid created ID");
        ids.push(id);
        eprintln!("OWNED_DECOY_FIXTURE browser={browser} tabId={id} url={url} nonce={nonce}");
        call(
            &browser,
            &ctx,
            json!({"action":"wait","tab_id":id,"selector":"#owned"}),
        )
        .await?;
        let check = call(&browser, &ctx, json!({"action":"eval","tab_id":id,"script":"return JSON.stringify({url:location.href,title:document.title,value:document.querySelector('#owned')?.value})"})).await?;
        ensure!(
            check.to_string().contains(&url) && check.to_string().contains(&nonce),
            "fresh fixture identity mismatch: {check}"
        );
    }
    ensure!(ids[0] != ids[1], "creator reused a tab");
    call(
        &browser,
        &ctx,
        json!({"action":"select_tab","tab_id":ids[1],"focus":true}),
    )
    .await?;
    let decoy_before = call(&browser, &ctx, json!({"action":"eval","tab_id":ids[1],"script":"return JSON.stringify({url:location.href,title:document.title,value:document.querySelector('#owned').value,changed:document.body.dataset.changed||''})"})).await?;
    let read = call(
        &browser,
        &ctx,
        json!({"action":"get_content","tab_id":ids[0]}),
    )
    .await?;
    ensure!(
        read.to_string().contains(&format!("{nonce}/{nonce}/first")),
        "explicit read missed first-tab receipt: {read}"
    );
    // Re-select the exact owned decoy before each target operation.
    call(
        &browser,
        &ctx,
        json!({"action":"select_tab","tab_id":ids[1],"focus":true}),
    )
    .await?;
    call(
        &browser,
        &ctx,
        json!({"action":"type","tab_id":ids[0],"selector":"#owned","text":nonce,"clear":true}),
    )
    .await?;
    call(
        &browser,
        &ctx,
        json!({"action":"select_tab","tab_id":ids[1],"focus":true}),
    )
    .await?;
    let script = format!(
        "if(location.href!=={})throw Error('wrong fixture');document.body.dataset.changed={};return JSON.stringify({{value:document.querySelector('#owned').value,changed:document.body.dataset.changed}})",
        serde_json::to_string(&format!("{base}{nonce}/first"))?,
        serde_json::to_string(&nonce)?
    );
    let changed = call(
        &browser,
        &ctx,
        json!({"action":"eval","tab_id":ids[0],"script":script}),
    )
    .await?;
    ensure!(
        changed.to_string().matches(&nonce).count() >= 2,
        "first tab was not changed: {changed}"
    );
    let decoy_after = call(&browser, &ctx, json!({"action":"eval","tab_id":ids[1],"script":"return JSON.stringify({url:location.href,title:document.title,value:document.querySelector('#owned').value,changed:document.body.dataset.changed||''})"})).await?;
    ensure!(
        decoy_before == decoy_after,
        "decoy changed: {decoy_before} -> {decoy_after}"
    );
    eprintln!(
        "Owned {browser} fixture tabs retained: first={} decoy={} nonce={nonce}",
        ids[0], ids[1]
    );
    Ok(())
}
