use super::*;

#[test]
fn press_script_uses_selector_when_present() {
    let script = build_press_script(Some("Enter"), Some("#email")).unwrap();
    assert!(script.contains("document.querySelector"));
    assert!(script.contains("Enter"));
}

#[test]
fn content_formatter_prefers_content_text() {
    let rendered = format_content_result(&json!({"content": "hello", "title": "x"}));
    assert_eq!(rendered, "hello");
}

#[test]
fn snapshot_maps_to_annotated_get_content() {
    let input = BrowserInput {
        action: "snapshot".into(),
        browser: None,
        provider_action: None,
        params: None,
        url: None,
        tab_id: Some(7),
        window_id: None,
        frame_id: Some(3),
        all_frames: Some(true),
        selector: None,
        text: None,
        contains: None,
        script: None,
        key: None,
        x: None,
        y: None,
        format: None,
        wait: None,
        new_tab: None,
        focus: None,
        clear: None,
        submit: None,
        page_world: None,
        position: None,
        behavior: None,
        timeout_ms: None,
        path: None,
        fields: None,
        scroll_to: None,
    };

    let (action, params, _) = bridge_request("snapshot", &input).unwrap();
    assert_eq!(action, "getContent");
    assert_eq!(params["format"], "annotated");
    assert_eq!(params["tabId"], 7);
    assert_eq!(params["frameId"], 3);
    assert_eq!(params["allFrames"], true);
}

#[test]
fn eval_maps_script_and_page_world() {
    let input = BrowserInput {
        action: "eval".into(),
        browser: None,
        provider_action: None,
        params: None,
        url: None,
        tab_id: None,
        window_id: None,
        frame_id: None,
        all_frames: None,
        selector: None,
        text: None,
        contains: None,
        script: Some("return document.title".into()),
        key: None,
        x: None,
        y: None,
        format: None,
        wait: None,
        new_tab: None,
        focus: None,
        clear: None,
        submit: None,
        page_world: Some(true),
        position: None,
        behavior: None,
        timeout_ms: None,
        path: None,
        fields: None,
        scroll_to: None,
    };

    let (action, params, _) = bridge_request("eval", &input).unwrap();
    assert_eq!(action, "evaluate");
    assert_eq!(params["script"], "return document.title");
    assert_eq!(params["pageWorld"], true);
}

#[test]
fn interactables_maps_to_bridge_action() {
    let input = BrowserInput {
        action: "interactables".into(),
        browser: None,
        provider_action: None,
        params: None,
        url: None,
        tab_id: Some(9),
        window_id: None,
        frame_id: None,
        all_frames: None,
        selector: Some("main".into()),
        text: None,
        contains: None,
        script: None,
        key: None,
        x: None,
        y: None,
        format: None,
        wait: None,
        new_tab: None,
        focus: None,
        clear: None,
        submit: None,
        page_world: None,
        position: None,
        behavior: None,
        timeout_ms: None,
        path: None,
        fields: None,
        scroll_to: None,
    };

    let (action, params, _) = bridge_request("interactables", &input).unwrap();
    assert_eq!(action, "getInteractables");
    assert_eq!(params["tabId"], 9);
    assert_eq!(params["selector"], "main");
}

#[test]
fn schema_exposes_advanced_browser_fields() {
    let schema = BrowserTool::new().parameters_schema();
    let props = schema["properties"]
        .as_object()
        .expect("browser schema should have properties");

    assert!(props.contains_key("action"));
    assert!(props.contains_key("browser"));
    assert!(props.contains_key("url"));
    assert!(props.contains_key("tab_id"));
    assert!(props.contains_key("frame_id"));
    assert!(props.contains_key("selector"));
    assert!(props.contains_key("text"));
    assert!(props.contains_key("contains"));
    assert!(props.contains_key("script"));
    assert!(props.contains_key("key"));
    assert!(props.contains_key("x"));
    assert!(props.contains_key("y"));
    assert!(props.contains_key("format"));
    assert!(props.contains_key("wait"));
    assert!(props.contains_key("new_tab"));
    assert!(props.contains_key("timeout_ms"));
    assert!(props.contains_key("path"));
    assert!(props.contains_key("fields"));
    assert!(props.contains_key("provider_action"));
    assert!(props.contains_key("params"));
    assert!(props.contains_key("all_frames"));
    assert!(props.contains_key("focus"));
    assert!(props.contains_key("clear"));
    assert!(props.contains_key("submit"));
    assert!(props.contains_key("page_world"));
    assert!(props.contains_key("position"));
    assert!(props.contains_key("behavior"));
    assert!(props.contains_key("scroll_to"));
}

#[test]
fn resolve_provider_accepts_auto_and_firefox() {
    assert!(resolve_provider(Some("auto")).is_ok());
    assert!(resolve_provider(Some("firefox")).is_ok());
}

#[test]
fn resolve_provider_rejects_unsupported_browser() {
    let err = resolve_provider(Some("chrome"))
        .err()
        .expect("chrome should not resolve yet");
    assert!(
        err.to_string()
            .contains("not wired into the built-in browser tool")
    );
}

#[test]
fn prepend_setup_message_preserves_images_and_metadata() {
    let output = ToolOutput::new("done")
        .with_title("browser screenshot")
        .with_metadata(json!({"backend": "firefox_agent_bridge"}))
        .with_labeled_image("image/png", "abc", "shot");

    let output = prepend_setup_message(output, "setup log");
    assert!(output.output.starts_with("setup log\n\ndone"));
    assert_eq!(output.images.len(), 1);
    assert_eq!(output.title.as_deref(), Some("browser screenshot"));
    assert_eq!(output.metadata.as_ref().unwrap()["setup_ran"], true);
    assert_eq!(
        output.metadata.as_ref().unwrap()["backend"],
        "firefox_agent_bridge"
    );
}

#[test]
fn description_tells_models_to_check_status_before_setup() {
    let tool = BrowserTool::new();
    let description = tool.description();
    assert!(description.contains("action='status'"));
    assert!(description.contains("setup only if not ready"));
}

#[cfg(unix)]
#[tokio::test]
async fn readiness_does_not_trust_a_stale_setup_marker() {
    use std::os::unix::fs::PermissionsExt;

    let _guard = jcode_base::storage::lock_test_env();
    let prev_home = std::env::var_os("JCODE_HOME");
    let prev_autolaunch = std::env::var_os("JCODE_BROWSER_AUTOLAUNCH");
    let temp = tempfile::TempDir::new().expect("create temp dir");
    jcode_base::env::set_var("JCODE_HOME", temp.path());
    // Keep the test hermetic: never launch a real Firefox from here.
    jcode_base::env::set_var("JCODE_BROWSER_AUTOLAUNCH", "0");

    let browser_dir = temp.path().join("browser");
    std::fs::create_dir_all(&browser_dir).expect("create browser dir");
    let browser = browser_dir.join("browser");
    std::fs::write(&browser, "#!/bin/sh\nexit 1\n").expect("write fake browser");
    let mut perms = std::fs::metadata(&browser)
        .expect("stat fake browser")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&browser, perms).expect("chmod fake browser");
    std::fs::write(browser_dir.join("firefox-agent-bridge-host"), "host").expect("write fake host");
    std::fs::write(browser_dir.join(".setup-complete"), "complete").expect("write setup marker");

    let error = ensure_firefox_ready()
        .await
        .expect_err("stale setup marker must not bypass live readiness");
    let message = error.to_string();
    assert!(message.contains("not responding"), "{message}");
    assert!(
        message.contains("Do not retry browser actions"),
        "{message}"
    );
    assert!(message.contains("capability discovery"), "{message}");

    if let Some(prev_home) = prev_home {
        jcode_base::env::set_var("JCODE_HOME", prev_home);
    } else {
        jcode_base::env::remove_var("JCODE_HOME");
    }
    if let Some(prev_autolaunch) = prev_autolaunch {
        jcode_base::env::set_var("JCODE_BROWSER_AUTOLAUNCH", prev_autolaunch);
    } else {
        jcode_base::env::remove_var("JCODE_BROWSER_AUTOLAUNCH");
    }
}

/// Live acceptance against a real hwatu daemon. Ignored by default:
/// requires HWATU_SOCKET pointing at a running hwatud (see
/// docs or the container bridge). Run with:
///   HWATU_SOCKET=... cargo test -p jcode-app-core hwatu_live -- --ignored
#[cfg(test)]
mod hwatu_live {
    use crate::tool::{Tool, ToolContext};
    use crate::tool::browser::BrowserTool;
    use jcode_tool_core::ToolExecutionMode;
    use serde_json::json;

    fn ctx() -> ToolContext {
        ToolContext {
            session_id: "hwatu-live".into(),
            message_id: "m".into(),
            tool_call_id: "t".into(),
            working_dir: Some(std::env::temp_dir()),
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::Direct,
        }
    }

    #[tokio::test]
    #[ignore = "needs a live hwatu daemon (HWATU_SOCKET)"]
    async fn hwatu_live_end_to_end() {
        let tool = BrowserTool::new();

        // auto must prefer hwatu while its socket exists (no explicit
        // browser passed): the backend metadata proves the routing.
        let out = tool
            .execute(json!({"action": "status"}), ctx())
            .await
            .expect("auto status");
        let backend = out
            .metadata
            .as_ref()
            .and_then(|m| m.get("backend"))
            .and_then(|b| b.as_str())
            .unwrap_or("");
        assert_eq!(backend, "hwatu", "auto did not route to hwatu: {backend}");

        // status must identify the hwatu backend as ready
        let out = tool
            .execute(json!({"action": "status", "browser": "hwatu"}), ctx())
            .await
            .expect("status");
        assert!(
            out.output.contains("running"),
            "daemon not running: {}",
            out.output
        );

        // open a real page headless
        let out = tool
            .execute(
                json!({"action": "open", "browser": "hwatu", "url": "https://example.com"}),
                ctx(),
            )
            .await
            .expect("open");
        let meta = out.metadata.clone().expect("metadata");
        let wid = meta["window"]["id"].as_u64().expect("window id");

        // wait for load, then extract content through the public tool API
        tool.execute(
            json!({"action": "wait", "browser": "hwatu", "window_id": wid}),
            ctx(),
        )
        .await
        .expect("wait");
        let out = tool
            .execute(
                json!({"action": "get_content", "browser": "hwatu", "window_id": wid, "format": "title"}),
                ctx(),
            )
            .await
            .expect("get_content");
        assert!(
            out.output.contains("Example Domain"),
            "unexpected content: {}",
            out.output
        );

        // snapshot (interactables) and eval
        let out = tool
            .execute(
                json!({"action": "eval", "browser": "hwatu", "window_id": wid, "script": "return document.title"}),
                ctx(),
            )
            .await
            .expect("eval");
        assert!(out.output.contains("Example Domain"), "{}", out.output);

        // screenshot returns an inline image
        let out = tool
            .execute(
                json!({"action": "screenshot", "browser": "hwatu", "window_id": wid}),
                ctx(),
            )
            .await
            .expect("screenshot");
        assert!(!out.images.is_empty(), "no screenshot image attached");

        // provider_command escape hatch reaches the coverage verbs
        let out = tool
            .execute(
                json!({"action": "provider_command", "browser": "hwatu",
                       "provider_action": "auth_context", "params": {"id": wid}}),
                ctx(),
            )
            .await
            .expect("auth_context");
        assert!(out.output.contains("cookie"), "{}", out.output);

        // close through the escape hatch too
        tool.execute(
            json!({"action": "provider_command", "browser": "hwatu",
                   "provider_action": "close", "params": {"id": wid}}),
            ctx(),
        )
        .await
        .expect("close");
    }
}
