//! Purpose: inspect the attached MCP manager and review explicit human controls.

use super::*;
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) struct McpState {
    data: Value,
    busy: bool,
    action: Option<Vec<String>>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn item(label: impl Into<String>, action: ItemAction) -> Item {
    Item {
        group: None,
        icon: None,
        label: label.into(),
        meta: Vec::new(),
        action: Some(action),
    }
}

fn action(label: &str, args: &[&str]) -> Item {
    item(
        label,
        ItemAction::Mcp(args.iter().map(|s| (*s).into()).collect()),
    )
}

pub(super) fn pan(value: &str, column: usize) -> String {
    let clean = tasks::output_line(value);
    let mut skipped = 0;
    clean
        .graphemes(true)
        .skip_while(|part| {
            if skipped >= column {
                return false;
            }
            skipped += UnicodeWidthStr::width(*part);
            true
        })
        .collect()
}

pub(super) fn handle_body_key(view: &mut View, code: KeyCode) -> bool {
    if view.searchable {
        return false;
    }
    match code {
        KeyCode::Up => view.body_scroll = view.body_scroll.saturating_sub(1),
        KeyCode::Down => view.body_scroll = view.body_scroll.saturating_add(1),
        KeyCode::PageUp => view.body_scroll = view.body_scroll.saturating_sub(10),
        KeyCode::PageDown => view.body_scroll = view.body_scroll.saturating_add(10),
        KeyCode::Home => view.body_scroll = 0,
        KeyCode::End => view.body_scroll = view.body.len(),
        KeyCode::Left => view.body_column = view.body_column.saturating_sub(1),
        KeyCode::Right => {
            let max = view
                .body
                .iter()
                .map(|line| UnicodeWidthStr::width(line.as_str()))
                .max()
                .unwrap_or(0);
            view.body_column = view
                .body_column
                .saturating_add(1)
                .min(max.saturating_sub(1));
        }
        _ => return false,
    }
    view.body_scroll = view.body_scroll.min(view.body.len().saturating_sub(1));
    true
}

impl Dialog {
    pub(crate) fn mcp() -> Self {
        let mut dialog = Self {
            stack: Vec::new(),
            tasks: None,
            plugin: None,
            status: Some("Loading MCP state…".into()),
            mcp: Some(McpState {
                data: json!({"servers": []}),
                busy: true,
                action: Some(Vec::new()),
            }),
        };
        dialog.stack.push(dialog.mcp_view(&Route::Mcp));
        dialog
    }

    pub(crate) fn is_mcp(&self) -> bool {
        self.mcp.is_some()
    }

    pub(crate) fn take_mcp_action(&mut self) -> Option<Vec<String>> {
        self.mcp.as_mut()?.action.take()
    }

    pub(super) fn queue_mcp_action(&mut self, args: Vec<String>) {
        if let Some(state) = &mut self.mcp
            && !state.busy
        {
            state.busy = true;
            state.action = Some(args);
            self.status = Some("Waiting for MCP result…".into());
        }
    }

    pub(crate) fn mcp_status(&mut self, message: String, busy: bool) {
        if let Some(state) = &mut self.mcp {
            state.busy = busy;
        }
        self.status = Some(tasks::single_line(&message));
    }

    pub(crate) fn set_mcp_result(&mut self, data: Value, message: String) {
        let Some(state) = &mut self.mcp else {
            return;
        };
        state.busy = false;
        if !data["servers"].is_array() {
            self.reset_mcp_snapshot("MCP response has no server snapshot; refresh before acting");
            return;
        }
        let authentication = data["action_status"] == "requires_terminal";
        state.data = data;
        self.status = Some(tasks::single_line(&message));
        self.rebuild();
        if authentication {
            self.stack.push(self.mcp_view(&Route::McpAuth));
        }
    }

    pub(crate) fn reset_mcp_snapshot(&mut self, message: &str) {
        if let Some(state) = &mut self.mcp {
            state.data = json!({"servers": []});
            state.busy = false;
            state.action = None;
            self.stack.truncate(1);
            self.rebuild();
            self.status = Some(message.into());
        }
    }

    fn mcp_server(&self, name: &str) -> Option<&Value> {
        self.mcp.as_ref()?.data["servers"]
            .as_array()?
            .iter()
            .find(|row| row["name"] == name)
    }

    pub(super) fn mcp_view(&self, route: &Route) -> View {
        let mut view = View::new(route.clone(), "MCP servers");
        let Some(state) = &self.mcp else {
            return view;
        };
        let approval = &state.data["project_approval"];
        match route {
            Route::Mcp => {
                view.searchable = true;
                view.empty = "No MCP servers in this session".into();
                if let Some(servers) = state.data["servers"].as_array() {
                    for server in servers {
                        let Some(name) = server["name"].as_str() else {
                            continue;
                        };
                        let mut row = item(name, ItemAction::Open(Route::McpServer(name.into())));
                        row.meta =
                            vec![text(server, "status").into(), text(server, "scope").into()];
                        view.items.push(row);
                    }
                }
                if let Some(review) = project_route(approval) {
                    view.items.push(item(
                        "Review whole-project MCP scope",
                        ItemAction::Open(review),
                    ));
                }
                view.items.push(action("Refresh", &[]));
            }
            Route::McpServer(name) => {
                let Some(server) = self.mcp_server(name) else {
                    view.title.clear();
                    return view;
                };
                view.title = format!("MCP server: {name}");
                for (key, label) in [
                    ("status", "Status"),
                    ("transport", "Transport"),
                    ("target", "Target"),
                    ("source", "Source"),
                    ("scope", "Scope"),
                    ("config_location", "Configuration"),
                    ("auth", "Authentication"),
                    ("auth_scope", "Credential scope"),
                    ("auth_resource", "Credential endpoint"),
                    ("error", "Issue"),
                ] {
                    if let Some(value) = server[key].as_str() {
                        view.body.push(format!("{label}: {value}"));
                    }
                }
                view.body.push(format!(
                    "Startup enabled: {}",
                    server["enabled"].as_bool().unwrap_or(false)
                ));
                view.body.push(format!(
                    "Tools: {}",
                    server["tools"].as_array().map_or(0, Vec::len)
                ));
                if server["status"] == "connected" {
                    view.items.push(item(
                        "View tools",
                        ItemAction::Open(Route::McpTools(name.clone())),
                    ));
                    view.items
                        .push(action("Disconnect this session", &["disconnect", name]));
                }
                if server["configured"] == true {
                    view.items.push(action(
                        "Reconnect once (keep startup setting)",
                        &["reconnect", name],
                    ));
                    if matches!(text(server, "transport"), "http" | "sse")
                        && server["auth"] != "static header"
                    {
                        view.items.push(action(
                            "Authentication instructions for MCP host",
                            &["authenticate", name],
                        ));
                        let endpoint = text(server, "auth_resource");
                        if server["auth"] == "credentials stored" && !endpoint.is_empty() {
                            view.items.push(item(
                                "Review clearing endpoint credentials",
                                ItemAction::Open(Route::McpClearAuth(
                                    name.clone(),
                                    endpoint.into(),
                                )),
                            ));
                        }
                    }
                }
                if let Some(review) = project_route(approval) {
                    view.items.push(item(
                        "Review whole-project MCP scope",
                        ItemAction::Open(review),
                    ));
                }
                view.items.push(action("Refresh", &[]));
            }
            Route::McpTools(name) => {
                let Some(server) = self.mcp_server(name) else {
                    view.title.clear();
                    return view;
                };
                view.title = format!("MCP tools: {name}");
                view.searchable = true;
                view.empty = "No tools available".into();
                if let Some(tools) = server["tools"].as_array() {
                    for tool in tools {
                        let Some(tool_name) = tool["name"].as_str() else {
                            continue;
                        };
                        let mut row = item(
                            tool_name,
                            ItemAction::Open(Route::McpTool(name.clone(), tool_name.into())),
                        );
                        row.meta = hints(tool);
                        row.meta.push(text(tool, "callable").into());
                        view.items.push(row);
                    }
                }
            }
            Route::McpTool(server, name) => {
                let tool = self
                    .mcp_server(server)
                    .and_then(|row| row["tools"].as_array())
                    .and_then(|rows| rows.iter().find(|row| row["name"] == *name));
                let Some(tool) = tool else {
                    view.title.clear();
                    return view;
                };
                view.title = format!("MCP tool: {name}");
                view.body = vec![
                    format!("Server: {server}"),
                    format!("Callable: {}", text(tool, "callable")),
                ];
                let advisory = hints(tool);
                if !advisory.is_empty() {
                    view.body.push(format!(
                        "Server advisory hints (not permissions): {}",
                        advisory.join(", ")
                    ));
                }
                view.body.push("Description:".into());
                view.body
                    .extend(text(tool, "description").lines().map(str::to_owned));
                view.body.push("Input schema:".into());
                match serde_json::to_string_pretty(&tool["input_schema"]) {
                    Ok(schema) => view.body.extend(schema.lines().map(str::to_owned)),
                    Err(error) => view.body.push(format!("Schema unavailable: {error}")),
                }
            }
            Route::McpReview(root, digest, revoke) => {
                if project_route(approval).as_ref() != Some(route) {
                    view.title.clear();
                    return view;
                }
                view.title = "Review whole-project MCP scope".into();
                view.body = vec![format!("Project: {root}"),format!("Digest: {digest}"),"Scope: every MCP definition in this project snapshot".into(),format!("Definitions: {}",approval["item_count"]),"Secret-looking configuration values below are redacted; the digest covers the exact snapshot.".into()];
                if let Some(lines) = approval["lines"].as_array() {
                    view.body
                        .extend(lines.iter().filter_map(Value::as_str).map(str::to_owned));
                }
                view.items.push(item("Cancel", ItemAction::Back));
                view.items.push(action(
                    if *revoke {
                        "Revoke this project's MCP approval"
                    } else {
                        "Approve this whole-project MCP snapshot"
                    },
                    &[
                        if *revoke {
                            "revoke_project"
                        } else {
                            "approve_project"
                        },
                        root,
                        digest,
                    ],
                ));
            }
            Route::McpClearAuth(name, endpoint) => {
                let valid = self.mcp_server(name).is_some_and(|server| {
                    server["configured"] == true
                        && matches!(text(server, "transport"), "http" | "sse")
                        && server["auth_resource"] == *endpoint
                        && server["auth"] == "credentials stored"
                        && server["auth"] != "static header"
                });
                if !valid {
                    view.title.clear();
                    return view;
                }
                view.title = "Review clearing MCP credentials".into();
                view.body = vec![
                    format!("Server: {name}"),
                    format!("Endpoint: {endpoint}"),
                    "Clears local OAuth credentials shared by every matching configuration.".into(),
                    "This session disconnects. Other sessions may retain loaded tokens.".into(),
                    "Server-side authorization is unchanged.".into(),
                ];
                view.items = vec![
                    item("Cancel", ItemAction::Back),
                    action(
                        "Clear credentials for this endpoint",
                        &["clear_auth", name, endpoint],
                    ),
                ];
            }
            Route::McpAuth => {
                view.title = "Authenticate on the MCP host".into();
                view.body = vec![
                    "Run these exact arguments on the MCP host, not the client computer.".into(),
                    "For SSH, forward the host's displayed loopback callback port.".into(),
                    "No browser is opened automatically. Arguments are shown as JSON strings:"
                        .into(),
                ];
                if let Some(args) = state.data["login_command"].as_array().filter(|args| {
                    args.iter().all(Value::is_string)
                        && args.iter().any(|arg| arg == "--no-browser")
                }) {
                    for arg in args.iter().filter_map(Value::as_str) {
                        match serde_json::to_string(arg) {
                            Ok(arg) => view.body.push(arg),
                            Err(error) => view.body.push(format!("Argument unavailable: {error}")),
                        }
                    }
                } else {
                    view.body = vec!["No valid no-browser login arguments were returned. Request host instructions again before authenticating.".into()];
                }
            }
            _ => view.title.clear(),
        }
        view
    }
}

fn project_route(approval: &Value) -> Option<Route> {
    let root = approval["root"].as_str()?;
    let digest = approval["digest"].as_str()?;
    let trusted = approval["trusted"].as_bool()?;
    let lines = approval["lines"].as_array()?;
    if approval["scope"] != "mcp"
        || root.is_empty()
        || digest.is_empty()
        || approval["item_count"].as_u64().is_none()
        || approval["redacted"].as_bool().is_none()
        || !lines.iter().all(Value::is_string)
    {
        return None;
    }
    Some(Route::McpReview(root.into(), digest.into(), trusted))
}

fn hints(tool: &Value) -> Vec<String> {
    [
        ("readOnlyHint", "read-only"),
        ("destructiveHint", "destructive"),
        ("openWorldHint", "open-world"),
    ]
    .into_iter()
    .filter(|(key, _)| tool["annotations"][key].as_bool() == Some(true))
    .map(|(_, label)| label.into())
    .collect()
}

#[cfg(test)]
#[path = "dialog_mcp_tests.rs"]
mod tests;
