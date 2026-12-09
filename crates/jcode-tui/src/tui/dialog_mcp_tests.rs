//! Purpose: exercise MCP view identities, confirmation defaults and complete reviews.
use super::*;

fn snapshot() -> Value {
    json!({
        "servers": [{
            "name": "exact ' 界 server", "status": "connected", "enabled": false,
            "configured": true, "transport": "http", "target": "https://example.test/mcp",
            "source": "user fallback", "scope": "user", "config_location": "/host with spaces/mcp.json",
            "auth": "credentials stored", "auth_resource": "https://example.test/mcp",
            "tools": [{"name": "tool exact", "callable": "alias_2", "description": "Complete description",
                "input_schema": {"type": "object", "properties": {"required_param": {"type": "string"}}, "required": ["required_param"]}}]
        }],
        "project_approval": {"root": "/host project 界", "digest": "sha256:reviewed", "scope": "mcp", "item_count": 2,
            "lines": ["first project definition", "second project definition"], "redacted": true, "trusted": false}
    })
}

fn ready() -> Dialog {
    let mut dialog = Dialog::mcp();
    assert_eq!(dialog.take_mcp_action(), Some(Vec::new()));
    dialog.set_mcp_result(snapshot(), "MCP state refreshed".into());
    dialog
}

fn open(dialog: &mut Dialog, route: Route) {
    dialog.stack.push(dialog.mcp_view(&route));
}

fn render(dialog: &Dialog, width: u16, height: u16) -> String {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| dialog.render(frame, frame.area()))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
}

#[test]
fn mcp_project_confirmation_defaults_to_cancel_and_uses_whole_review_identity() {
    let mut dialog = ready();
    let route = project_route(&snapshot()["project_approval"]).unwrap();
    open(&mut dialog, route.clone());
    let page = dialog.stack.last().unwrap();
    assert!(
        page.body
            .iter()
            .any(|line| line.contains("every MCP definition"))
    );
    assert!(
        page.body
            .iter()
            .any(|line| line == "second project definition")
    );
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(dialog.take_mcp_action().is_none());
    open(&mut dialog, route);
    dialog.handle_key(KeyCode::Tab, KeyModifiers::NONE);
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        dialog.take_mcp_action(),
        Some(vec![
            "approve_project".into(),
            "/host project 界".into(),
            "sha256:reviewed".into()
        ])
    );
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        dialog.take_mcp_action().is_none(),
        "one explicit action cannot send twice"
    );
}

#[test]
fn mcp_changed_scope_invalidates_review_and_malformed_scopes_offer_no_grant() {
    let mut dialog = ready();
    open(
        &mut dialog,
        project_route(&snapshot()["project_approval"]).unwrap(),
    );
    dialog.handle_key(KeyCode::Tab, KeyModifiers::NONE);
    let mut changed = snapshot();
    changed["project_approval"]["digest"] = json!("sha256:new");
    dialog.set_mcp_result(changed, "changed".into());
    assert_eq!(dialog.stack.len(), 1);
    assert!(dialog.take_mcp_action().is_none());
    for (field, value) in [
        ("scope", json!("other")),
        ("redacted", json!("false")),
        ("lines", json!(["line", 3])),
        ("digest", json!("")),
        ("item_count", json!(null)),
    ] {
        let mut data = snapshot();
        data["project_approval"][field] = value;
        assert!(
            project_route(&data["project_approval"]).is_none(),
            "{field}"
        );
    }
    let mut trusted = snapshot();
    trusted["project_approval"]["trusted"] = json!(true);
    assert!(matches!(
        project_route(&trusted["project_approval"]),
        Some(Route::McpReview(_, _, true))
    ));
}

#[test]
fn mcp_clear_auth_reviews_endpoint_shared_scope_and_defaults_to_cancel() {
    let mut dialog = ready();
    let route = Route::McpClearAuth(
        "exact ' 界 server".into(),
        "https://example.test/mcp".into(),
    );
    open(&mut dialog, route.clone());
    let page = dialog.stack.last().unwrap();
    let body = page.body.join("\n");
    assert!(body.contains("every matching configuration"));
    assert!(body.contains("retain loaded tokens"));
    assert!(body.contains("Server-side authorization is unchanged"));
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(dialog.take_mcp_action().is_none());
    open(&mut dialog, route);
    dialog.handle_key(KeyCode::Tab, KeyModifiers::NONE);
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        dialog.take_mcp_action(),
        Some(vec![
            "clear_auth".into(),
            "exact ' 界 server".into(),
            "https://example.test/mcp".into()
        ])
    );
}

#[test]
fn mcp_controls_use_live_state_without_persistent_toggle_or_static_header_auth() {
    let mut dialog = ready();
    let view = dialog.mcp_view(&Route::McpServer("exact ' 界 server".into()));
    let labels: Vec<_> = view.items.iter().map(|item| item.label.as_str()).collect();
    assert!(labels.contains(&"View tools"));
    assert!(labels.contains(&"Reconnect once (keep startup setting)"));
    assert!(
        !labels
            .iter()
            .any(|label| matches!(*label, "Enable" | "Disable" | "Approve this server"))
    );
    assert!(view.body.iter().any(|line| line == "Source: user fallback"));
    let mut data = snapshot();
    data["servers"][0]["auth"] = json!("static header");
    dialog.set_mcp_result(data.clone(), "refreshed".into());
    let view = dialog.mcp_view(&Route::McpServer("exact ' 界 server".into()));
    assert!(!view.items.iter().any(|item| matches!(&item.action,Some(ItemAction::Mcp(args)) if args.first().is_some_and(|action| action.contains("auth")))));
    data["servers"][0]["configured"] = json!(false);
    dialog.set_mcp_result(data, "refreshed".into());
    let view = dialog.mcp_view(&Route::McpServer("exact ' 界 server".into()));
    assert!(!view.items.iter().any(|item| matches!(&item.action,Some(ItemAction::Mcp(args)) if args.first().is_some_and(|action| action == "reconnect"))));
}

#[test]
fn mcp_filter_tool_schema_and_optional_hints_preserve_exact_identities() {
    let mut dialog = ready();
    dialog.handle_key(KeyCode::Char('界'), KeyModifiers::SHIFT);
    dialog.handle_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        dialog.stack.last().unwrap().route,
        Route::McpServer("exact ' 界 server".into())
    );
    open(
        &mut dialog,
        Route::McpTool("exact ' 界 server".into(), "tool exact".into()),
    );
    let body = dialog.stack.last().unwrap().body.join("\n");
    assert!(body.contains("Callable: alias_2") && body.contains("required_param"));
    assert!(!body.contains("advisory hints"));
    let mut tool = snapshot()["servers"][0]["tools"][0].clone();
    tool["annotations"] =
        json!({"readOnlyHint":true,"destructiveHint":"true","openWorldHint":false});
    assert_eq!(hints(&tool), vec!["read-only"]);
}

#[test]
fn mcp_scope_review_scrolls_and_pans_without_splitting_graphemes_or_terminal_controls() {
    let mut dialog = ready();
    let mut data = snapshot();
    data["project_approval"]["lines"] = json!(
        (0..40)
            .map(|i| format!("definition {i} {} END-{i}", "界e\u{301}".repeat(30)))
            .collect::<Vec<_>>()
    );
    dialog.set_mcp_result(data.clone(), "ready".into());
    open(
        &mut dialog,
        project_route(&data["project_approval"]).unwrap(),
    );
    dialog.handle_key(KeyCode::End, KeyModifiers::NONE);
    assert!(render(&dialog, 35, 8).contains("definition 39"));
    for _ in 0..150 {
        dialog.handle_key(KeyCode::Right, KeyModifiers::NONE);
    }
    for _ in 0..8 {
        dialog.handle_key(KeyCode::Left, KeyModifiers::NONE);
    }
    let image = render(&dialog, 35, 8);
    assert!(image.contains("END-39"), "{image}");
    assert_eq!(pan("界e\u{301}tail", 2), "e\u{301}tail");
    assert!(
        !pan("\x1b[31mred\x1b[0m\u{9d}bad", 0)
            .chars()
            .any(char::is_control)
    );
    for width in [1, 2, 8, 35] {
        for height in [1, 2, 4, 8] {
            let image = render(&dialog, width, height);
            assert!(!image.chars().any(|ch| ch == '\x1b'));
        }
    }
}

#[test]
fn mcp_auth_guidance_displays_host_cwd_and_no_browser_argv_without_running_it() {
    let mut dialog = ready();
    let mut data = snapshot();
    data["action_status"] = json!("requires_terminal");
    data["login_command"] = json!([
        "jcode",
        "--cwd",
        "/host project 界",
        "mcp",
        "login",
        "exact ' 界 server",
        "--no-browser"
    ]);
    dialog.set_mcp_result(data, "Use host terminal".into());
    let view = dialog.stack.last().unwrap();
    assert_eq!(view.route, Route::McpAuth);
    let body = view.body.join("\n");
    assert!(
        body.contains("/host project 界")
            && body.contains("--no-browser")
            && body.contains("loopback callback")
    );
    assert!(view.items.is_empty());
    assert!(dialog.take_mcp_action().is_none());
}

#[test]
fn mcp_narrow_project_review_can_reach_every_horizontal_cell() {
    let mut dialog = ready();
    let mut data = snapshot();
    data["project_approval"]["lines"] = json!(["0123456789ABCDEF"]);
    dialog.set_mcp_result(data.clone(), "ready".into());
    open(
        &mut dialog,
        project_route(&data["project_approval"]).unwrap(),
    );
    dialog.handle_key(KeyCode::End, KeyModifiers::NONE);
    assert!(render(&dialog, 2, 8).contains("0…"));
    dialog.handle_key(KeyCode::Right, KeyModifiers::NONE);
    assert!(render(&dialog, 2, 8).contains("1…"));
}

#[test]
fn mcp_refreshed_body_resets_obsolete_horizontal_offset() {
    let mut dialog = ready();
    open(
        &mut dialog,
        Route::McpTool("exact ' 界 server".into(), "tool exact".into()),
    );
    dialog.handle_key(KeyCode::Right, KeyModifiers::NONE);
    assert!(dialog.stack.last().unwrap().body_column > 0);
    let mut data = snapshot();
    data["servers"][0]["tools"][0]["description"] = json!("Changed description");
    dialog.set_mcp_result(data, "changed".into());
    assert_eq!(dialog.stack.last().unwrap().body_column, 0);
}

#[test]
fn mcp_auth_guidance_rejects_partial_or_browser_enabling_arguments() {
    for args in [
        json!(["jcode", "mcp", "login", "server"]),
        json!(["jcode", 3, "--no-browser"]),
        json!("command"),
    ] {
        let mut dialog = ready();
        let mut data = snapshot();
        data["action_status"] = json!("requires_terminal");
        data["login_command"] = args;
        dialog.set_mcp_result(data, "instructions".into());
        let body = dialog.stack.last().unwrap().body.join("\n");
        assert!(body.contains("No valid no-browser"));
        assert!(!body.contains("\"jcode\""));
    }
}

#[test]
fn mcp_secret_free_project_review_still_offers_approval() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let previous = jcode_env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", home.path());
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join(".mcp.json"),
        r#"{"mcpServers":{"local":{"command":"node","args":["server.js"]}}}"#,
    )
    .unwrap();
    let review = crate::mcp::mcp_scope_review(project.path());
    match previous {
        Some(value) => crate::env::set_var("JCODE_HOME", value),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    let review = review.unwrap().unwrap();
    assert!(!review.redacted);
    let approval = json!({"root": project.path().to_str().unwrap(), "digest": review.digest,
        "scope": "mcp", "item_count": review.item_count, "lines": review.lines,
        "redacted": review.redacted, "trusted": false});
    assert!(matches!(
        project_route(&approval),
        Some(Route::McpReview(_, _, false))
    ));
}
