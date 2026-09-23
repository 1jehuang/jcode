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
        limit: None,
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
        limit: None,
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
        limit: None,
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

    /// Whole-surface pass: every mapped browser-tool action plus every
    /// coverage verb, through the public Tool::execute interface, on
    /// the daemon-side fixture. Requires HWATU_SOCKET and the fixture
    /// server the daemon can reach at 127.0.0.1:8900.
    #[tokio::test]
    #[ignore = "needs a live hwatu daemon (HWATU_SOCKET) plus fixture on daemon-side 127.0.0.1:8900"]
    async fn hwatu_live_whole_surface() {
        let tool = BrowserTool::new();
        let run = |args: serde_json::Value| {
            let tool = BrowserTool::new();
            async move { tool.execute(args, ctx()).await }
        };

        // open fixture headless
        let out = run(json!({"action": "open", "browser": "hwatu", "url": "http://127.0.0.1:8900/index.html"}))
            .await
            .expect("open");
        let wid = out.metadata.as_ref().unwrap()["window"]["id"]
            .as_u64()
            .expect("window id");
        run(json!({"action": "wait", "browser": "hwatu", "window_id": wid}))
            .await
            .expect("wait_load");

        // list_tabs
        let out = run(json!({"action": "list_tabs", "browser": "hwatu"})).await.expect("list_tabs");
        assert!(out.output.contains("index.html"), "list_tabs: {}", out.output);

        // snapshot + interactables
        let out = run(json!({"action": "snapshot", "browser": "hwatu", "window_id": wid}))
            .await
            .expect("snapshot");
        assert!(out.output.contains("hello coverage"), "snapshot: {}", out.output);
        run(json!({"action": "interactables", "browser": "hwatu", "window_id": wid}))
            .await
            .expect("interactables");

        // get_content in all four formats
        for (format, needle) in [
            ("text", "hello coverage"),
            ("html", "<h1>"),
            ("title", "Coverage Fixture"),
            ("links", "page2.html"),
        ] {
            let out = run(json!({"action": "get_content", "browser": "hwatu", "window_id": wid, "format": format}))
                .await
                .unwrap_or_else(|e| panic!("get_content {format}: {e}"));
            assert!(out.output.contains(needle), "get_content {format}: {}", out.output);
        }

        // type + click + wait(selector) + press
        run(json!({"action": "type", "browser": "hwatu", "window_id": wid,
                   "selector": "#user", "text": "surface-test"}))
            .await
            .expect("type");
        let out = run(json!({"action": "eval", "browser": "hwatu", "window_id": wid,
                             "script": "return document.getElementById('user').value"}))
            .await
            .expect("eval");
        assert!(out.output.contains("surface-test"), "typed value: {}", out.output);
        run(json!({"action": "wait", "browser": "hwatu", "window_id": wid, "selector": "h1"}))
            .await
            .expect("wait selector");
        run(json!({"action": "press", "browser": "hwatu", "window_id": wid, "key": "Tab"}))
            .await
            .expect("press");

        // fill_form via the schema's fields shape (select + checkbox)
        let out = run(json!({"action": "fill_form", "browser": "hwatu", "window_id": wid,
                             "fields": [
                                 {"selector": "#color", "value": "Green"},
                                 {"selector": "#agree", "checked": true}
                             ]}))
            .await
            .expect("fill_form");
        assert!(out.output.contains("\"filled\": 2") || out.output.contains("\"filled\":2"),
                "fill_form: {}", out.output);

        // scroll (position + default)
        run(json!({"action": "scroll", "browser": "hwatu", "window_id": wid, "position": "bottom"}))
            .await
            .expect("scroll bottom");
        run(json!({"action": "scroll", "browser": "hwatu", "window_id": wid}))
            .await
            .expect("scroll page");

        // upload into the hidden file input (daemon-side path)
        run(json!({"action": "upload", "browser": "hwatu", "window_id": wid,
                   "selector": "#hidden-input", "path": "/tmp/up.txt"}))
            .await
            .expect("upload");
        let out = run(json!({"action": "eval", "browser": "hwatu", "window_id": wid,
                             "script": "return document.getElementById('hidden-input').files.length"}))
            .await
            .expect("upload check");
        assert!(out.output.contains('1'), "upload landed: {}", out.output);

        // list_frames on the two-origin fixture
        run(json!({"action": "goto", "browser": "hwatu", "window_id": wid,
                   "url": "http://127.0.0.1:8900/frames.html"}))
            .await
            .expect("goto frames");
        let out = run(json!({"action": "list_frames", "browser": "hwatu", "window_id": wid}))
            .await
            .expect("list_frames");
        assert!(out.output.contains("\"accessible\": true") || out.output.contains("\"accessible\":true"),
                "frames same-origin: {}", out.output);
        assert!(out.output.contains("\"accessible\": false") || out.output.contains("\"accessible\":false"),
                "frames cross-origin: {}", out.output);

        // coverage verbs through provider_command: drop_file, fork,
        // list_forks, try_until, scout, list_downloads, fill_login otp
        run(json!({"action": "goto", "browser": "hwatu", "window_id": wid,
                   "url": "http://127.0.0.1:8900/index.html"}))
            .await
            .expect("goto back");
        let out = run(json!({"action": "provider_command", "browser": "hwatu",
                             "provider_action": "drop_file",
                             "params": {"id": wid, "selector": "#dropzone", "path": "/tmp/dp.txt"}}))
            .await
            .expect("drop_file");
        assert!(out.output.contains("dp.txt"), "drop_file: {}", out.output);

        let out = run(json!({"action": "provider_command", "browser": "hwatu",
                             "provider_action": "fork",
                             "params": {"id": wid, "name": "surface-fork"}}))
            .await
            .expect("fork");
        assert!(out.output.contains("surface-fork"), "fork: {}", out.output);
        let out = run(json!({"action": "provider_command", "browser": "hwatu",
                             "provider_action": "list_forks", "params": {}}))
            .await
            .expect("list_forks");
        assert!(out.output.contains("surface-fork"), "list_forks: {}", out.output);
        let fork_id = out.metadata.as_ref().unwrap()["value"]["forks"][0]["id"]
            .as_u64()
            .expect("fork id");
        run(json!({"action": "provider_command", "browser": "hwatu",
                   "provider_action": "close", "params": {"id": fork_id}}))
            .await
            .expect("close fork");

        let out = run(json!({"action": "provider_command", "browser": "hwatu",
                             "provider_action": "try_until",
                             "params": {"id": wid, "alternatives": [
                                 {"cmd": "click", "selector": "#missing"},
                                 {"cmd": "expect", "selector": "h1"}
                             ]}}))
            .await
            .expect("try_until");
        assert!(out.output.contains("\"success\": true") || out.output.contains("\"success\":true"),
                "try_until: {}", out.output);

        let out = run(json!({"action": "provider_command", "browser": "hwatu",
                             "provider_action": "scout",
                             "params": {"url": "http://127.0.0.1:8900/index.html", "max_pages": 2}}))
            .await
            .expect("scout");
        assert!(out.output.contains("visited"), "scout: {}", out.output);

        let out = run(json!({"action": "provider_command", "browser": "hwatu",
                             "provider_action": "list_downloads", "params": {}}))
            .await
            .expect("list_downloads");
        assert!(out.output.contains("downloads") || out.metadata.is_some(),
                "list_downloads: {}", out.output);

        let out = run(json!({"action": "provider_command", "browser": "hwatu",
                             "provider_action": "fill_login",
                             "params": {"id": wid, "kind": "otp"}}))
            .await
            .expect("fill_login otp");
        assert!(out.output.contains("filled"), "fill_login: {}", out.output);
        let out = run(json!({"action": "eval", "browser": "hwatu", "window_id": wid,
                             "script": "return document.getElementById('otp').value"}))
            .await
            .expect("otp landed");
        assert!(out.output.contains("123456"), "otp value: {}", out.output);

        // the verification moat through the same public interface:
        // one-call check with screenshot
        let out = run(json!({"action": "provider_command", "browser": "hwatu",
                             "provider_action": "check",
                             "params": {"url": "http://127.0.0.1:8900/page3.html", "shot_data": true}}))
            .await
            .expect("check");
        assert!(out.output.contains("Page Three") || out.output.contains("page3"),
                "check: {}", out.output);

        run(json!({"action": "provider_command", "browser": "hwatu",
                   "provider_action": "close", "params": {"id": wid}}))
            .await
            .expect("close");
    }
}

#[test]
fn hwatu_open_forces_headless() {
    let input = BrowserInput {
        action: "open".into(),
        browser: Some("hwatu".into()),
        provider_action: None,
        params: None,
        url: Some("https://example.com".into()),
        tab_id: None,
        window_id: None,
        frame_id: None,
        all_frames: None,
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
        limit: None,
        path: None,
        fields: None,
        scroll_to: None,
    };
    let (req, _) = crate::tool::browser_hwatu::hwatu_request("open", &input).unwrap();
    assert_eq!(req["cmd"], "open");
    assert_eq!(req["mode"], "headless");
}

#[test]
fn hwatu_raw_open_cannot_override_mode() {
    let input = BrowserInput {
        action: "provider_command".into(),
        browser: Some("hwatu".into()),
        provider_action: Some("open".into()),
        params: Some(json!({"url": "https://example.com", "mode": "normal"})),
        url: None,
        tab_id: None,
        window_id: None,
        frame_id: None,
        all_frames: None,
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
        limit: None,
        path: None,
        fields: None,
        scroll_to: None,
    };
    let (req, _) = crate::tool::browser_hwatu::hwatu_request("provider_command", &input).unwrap();
    assert_eq!(req["mode"], "headless");
}

#[test]
fn hwatu_rejects_focus_stealing_verbs() {
    for cmd in ["focus", "jump"] {
        let input = BrowserInput {
            action: "provider_command".into(),
            browser: Some("hwatu".into()),
            provider_action: Some(cmd.into()),
            params: Some(json!({})),
            url: None,
            tab_id: None,
            window_id: None,
            frame_id: None,
            all_frames: None,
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
        limit: None,
            path: None,
            fields: None,
            scroll_to: None,
        };
        assert!(
            crate::tool::browser_hwatu::hwatu_request("provider_command", &input).is_err(),
            "{cmd} must be rejected"
        );
    }
}

#[test]
fn hwatu_rejects_immediate_handoff() {
    let input = BrowserInput {
        action: "provider_command".into(),
        browser: Some("hwatu".into()),
        provider_action: Some("handoff".into()),
        params: Some(json!({"id": 1, "reason": "captcha", "now": true})),
        url: None,
        tab_id: None,
        window_id: None,
        frame_id: None,
        all_frames: None,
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
        limit: None,
        path: None,
        fields: None,
        scroll_to: None,
    };
    assert!(crate::tool::browser_hwatu::hwatu_request("provider_command", &input).is_err());
}

#[test]
fn hwatu_nested_batch_open_forced_headless() {
    let input = BrowserInput {
        action: "provider_command".into(),
        browser: Some("hwatu".into()),
        provider_action: Some("batch".into()),
        params: Some(json!({"actions": [
            {"cmd": "open", "url": "https://example.com", "mode": "normal"},
            {"cmd": "snapshot"},
        ]})),
        url: None,
        tab_id: None,
        window_id: None,
        frame_id: None,
        all_frames: None,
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
        limit: None,
        path: None,
        fields: None,
        scroll_to: None,
    };
    let (req, _) = crate::tool::browser_hwatu::hwatu_request("provider_command", &input).unwrap();
    assert_eq!(req["actions"][0]["mode"], "headless");
}

#[test]
fn hwatu_nested_batch_rejects_focus() {
    let input = BrowserInput {
        action: "provider_command".into(),
        browser: Some("hwatu".into()),
        provider_action: Some("batch".into()),
        params: Some(json!({"actions": [{"cmd": "focus", "id": 1}]})),
        url: None,
        tab_id: None,
        window_id: None,
        frame_id: None,
        all_frames: None,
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
        limit: None,
        path: None,
        fields: None,
        scroll_to: None,
    };
    assert!(crate::tool::browser_hwatu::hwatu_request("provider_command", &input).is_err());
}

#[test]
fn hwatu_gap_verbs_are_input_only() {
    use crate::tool::browser_hwatu::{is_gap_verb, is_native_gap_err};
    for verb in [
        "click",
        "type",
        "fill_form",
        "press",
        "paste",
        "upload",
        "drop_file",
        "scroll",
    ] {
        assert!(is_gap_verb(verb), "{verb} should be a gap verb");
    }
    for verb in [
        "open", "eval", "snapshot", "screenshot", "check", "navigate", "list",
    ] {
        assert!(!is_gap_verb(verb), "{verb} must not route gap fallback");
    }
    let gap: anyhow::Error =
        anyhow::anyhow!("hwatu: unsupported on mac native M1: click (use open/eval/...)");
    assert!(is_native_gap_err(&gap));
    let dead: anyhow::Error = anyhow::anyhow!("hwatu daemon not reachable at /tmp/x");
    assert!(!is_native_gap_err(&dead));
    let page: anyhow::Error = anyhow::anyhow!("hwatu: click matched 0 elements");
    assert!(!is_native_gap_err(&page));
}

#[test]
fn hwatu_console_maps_clear_and_limit() {
    let input = BrowserInput {
        action: "console".into(),
        browser: Some("hwatu".into()),
        provider_action: None,
        params: None,
        url: None,
        tab_id: None,
        window_id: Some(3),
        frame_id: None,
        all_frames: None,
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
        clear: Some(true),
        submit: None,
        page_world: None,
        position: None,
        behavior: None,
        timeout_ms: None,
        limit: Some(10),
        path: None,
        fields: None,
        scroll_to: None,
    };
    let (req, title) =
        crate::tool::browser_hwatu::hwatu_request("console", &input).unwrap();
    assert_eq!(req["cmd"], "console");
    assert_eq!(req["id"], 3);
    assert_eq!(req["clear"], true);
    assert_eq!(req["limit"], 10);
    assert_eq!(title, "console");
}

#[test]
fn hwatu_m4_verbs_pass_through_escape_hatch() {
    for cmd in ["motion", "seek", "expect", "resize", "diff"] {
        let input = BrowserInput {
            action: "provider_command".into(),
            browser: Some("hwatu".into()),
            provider_action: Some(cmd.into()),
            params: Some(json!({})),
            url: None,
            tab_id: None,
            window_id: Some(1),
            frame_id: None,
            all_frames: None,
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
            limit: None,
            path: None,
            fields: None,
            scroll_to: None,
        };
        let (req, _) =
            crate::tool::browser_hwatu::hwatu_request("provider_command", &input).unwrap();
        assert_eq!(req["cmd"], cmd, "{cmd} must pass through");
    }
}

#[test]
fn hwatu_net_maps_clear_and_limit() {
    let input = BrowserInput {
        action: "net".into(),
        browser: Some("hwatu".into()),
        provider_action: None,
        params: None,
        url: None,
        tab_id: None,
        window_id: Some(2),
        frame_id: None,
        all_frames: None,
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
        limit: Some(5),
        path: None,
        fields: None,
        scroll_to: None,
    };
    let (req, title) = crate::tool::browser_hwatu::hwatu_request("net", &input).unwrap();
    assert_eq!(req["cmd"], "net");
    assert_eq!(req["id"], 2);
    assert_eq!(req["limit"], 5);
    assert_eq!(title, "net");
}

#[test]
fn hwatu_clear_site_data_passes_through() {
    let input = BrowserInput {
        action: "provider_command".into(),
        browser: Some("hwatu".into()),
        provider_action: Some("clear_site_data".into()),
        params: Some(json!({"profile": "profA"})),
        url: None,
        tab_id: None,
        window_id: None,
        frame_id: None,
        all_frames: None,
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
        limit: None,
        path: None,
        fields: None,
        scroll_to: None,
    };
    let (req, _) =
        crate::tool::browser_hwatu::hwatu_request("provider_command", &input).unwrap();
    assert_eq!(req["cmd"], "clear_site_data");
    assert_eq!(req["profile"], "profA");
}

#[test]
fn hwatu_clock_passes_through_escape_hatch() {
    let input = BrowserInput {
        action: "provider_command".into(),
        browser: Some("hwatu".into()),
        provider_action: Some("clock".into()),
        params: Some(json!({"action": "status"})),
        url: None,
        tab_id: None,
        window_id: Some(1),
        frame_id: None,
        all_frames: None,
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
        limit: None,
        path: None,
        fields: None,
        scroll_to: None,
    };
    let (req, _) =
        crate::tool::browser_hwatu::hwatu_request("provider_command", &input).unwrap();
    assert_eq!(req["cmd"], "clock");
    assert_eq!(req["action"], "status");
}
