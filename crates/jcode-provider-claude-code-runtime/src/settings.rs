//! Settings, instance resolution and the exact `claude` argv/env builder.

use std::path::PathBuf;

use jcode_provider_core::SessionLaunchContext;

pub use jcode_base::config::{
    ClaudeCodeConfig as ClaudeCodeSettings, ClaudeCodeInstanceConfig as ClaudeCodeInstance,
};

/// Permission modes the CLI understands. Anything else falls back to restrictive
/// `default`, never the configured omitted-setting bypass default.
pub const PERMISSION_MODES: &[&str] = &[
    "default",
    "acceptEdits",
    "bypassPermissions",
    "plan",
    "auto",
    "dontAsk",
];

/// Effort levels accepted by `claude --effort`.
pub const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Settings JSON that disables user hooks for probe and one-shot children.
pub const DISABLE_HOOKS_SETTINGS: &str = r#"{"disableAllHooks":true}"#;

/// Settings JSON that keeps claude-peers out of the persistent child. Its
/// channel pushes need `--dangerously-load-development-channels`, which a
/// backend never has, so its registration would be an inbox nobody reads,
/// named after the agent of whichever pane started the daemon. The jcode
/// session runs its own claude-peers server instead.
pub const DENY_CLAUDE_PEERS_SETTINGS: &str =
    r#"{"deniedMcpServers":[{"serverName":"claude-peers"}]}"#;

/// Claude Code 2.1 offers its todo tools only to models on its legacy list, so
/// a Claude 5 session has none, while jcode withholds its own `todo` as a
/// duplicate. Opt back in to TodoWrite (not the incremental Task tools), whose
/// full-list input the ACP adapter turns into a plan. Inherited or instance
/// settings win.
pub const TODO_TOOL_ENV: &[(&str, &str)] = &[
    ("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1"),
    ("CLAUDE_CODE_ENABLE_TASKS", "0"),
];

/// `--mcp-config` value that declares the in-process `jcode` SDK MCP server.
pub const JCODE_SDK_MCP_CONFIG: &str = r#"{"mcpServers":{"jcode":{"type":"sdk","name":"jcode"}}}"#;

/// Normalize a configured permission mode (case-insensitive match).
pub fn normalize_permission_mode(raw: &str) -> &'static str {
    let raw = raw.trim();
    PERMISSION_MODES
        .iter()
        .find(|mode| mode.eq_ignore_ascii_case(raw))
        .copied()
        .unwrap_or("default")
}

/// Instance arguments override the global mode for both startup and tool replies.
pub fn effective_permission_mode(configured: &str, args: &[String]) -> &'static str {
    let mut mode = normalize_permission_mode(configured);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--permission-mode" {
            mode = normalize_permission_mode(args.next().map(String::as_str).unwrap_or(""));
        } else if let Some(value) = arg.strip_prefix("--permission-mode=") {
            mode = normalize_permission_mode(value);
        } else if arg == "--dangerously-skip-permissions" {
            mode = "bypassPermissions";
        }
    }
    mode
}

/// Map a jcode reasoning effort onto a `--effort` level. `None` means "do not
/// pass the flag" (CLI default).
pub fn map_effort(effort: &str) -> Option<&'static str> {
    match effort.trim().to_ascii_lowercase().as_str() {
        "none" | "minimal" | "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

/// Strip jcode route prefixes from a model id.
pub fn normalize_model_id(model: &str) -> String {
    let model = model.trim();
    let model = model.strip_prefix("claude-code:").unwrap_or(model);
    model.trim().to_string()
}

/// How the child should open its Claude session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStart {
    /// Brand new session with a host-chosen UUID (`--session-id=<uuid>`).
    New(String),
    /// Continue an existing Claude session (`--resume=<id>`).
    Resume(String),
}

impl SessionStart {
    pub fn session_id(&self) -> &str {
        match self {
            Self::New(id) | Self::Resume(id) => id,
        }
    }
}

/// Everything needed to build the persistent child's argv.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub model: String,
    pub effort: Option<String>,
    pub permission_mode: String,
    pub setting_sources: Vec<String>,
    pub session: SessionStart,
    pub expose_mcp: bool,
    pub host_file_tools: Vec<String>,
    pub launch_args: Vec<String>,
    /// The jcode session's client MCP servers and tool env. A change restarts
    /// the child (resuming its Claude session) rather than editing it live.
    pub session_context: SessionLaunchContext,
}

/// `--mcp-config` JSON: the in-process `jcode` SDK server when exposed, plus
/// the session's client servers, which Claude Code spawns and owns itself.
/// `None` when there is nothing to declare.
pub fn mcp_config(spec: &SpawnSpec) -> Option<String> {
    let mut servers = serde_json::Map::new();
    for (name, server) in &spec.session_context.mcp_servers {
        if name == crate::control::JCODE_MCP_SERVER {
            jcode_base::logging::warn(
                "Claude Code: skipping a session MCP server named `jcode`, which jcode reserves",
            );
            continue;
        }
        servers.insert(name.clone(), server.clone());
    }
    if spec.expose_mcp {
        servers.insert(
            crate::control::JCODE_MCP_SERVER.to_string(),
            serde_json::json!({"type": "sdk", "name": crate::control::JCODE_MCP_SERVER}),
        );
    }
    if servers.is_empty() {
        return None;
    }
    if servers.len() == 1 && spec.expose_mcp {
        return Some(JCODE_SDK_MCP_CONFIG.to_string());
    }
    Some(serde_json::json!({ "mcpServers": servers }).to_string())
}

/// Build the exact argv (without the binary) for the persistent child.
pub fn build_argv(spec: &SpawnSpec) -> Vec<String> {
    let mut argv: Vec<String> = [
        "--output-format",
        "stream-json",
        "--verbose",
        "--input-format",
        "stream-json",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    let sources: Vec<&str> = spec
        .setting_sources
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    argv.push(format!("--setting-sources={}", sources.join(",")));

    argv.push("--model".into());
    argv.push(spec.model.clone());

    // Bound the CLI-owned transcript; its default grows to nearly 1M tokens.
    if !spec
        .launch_args
        .iter()
        .any(|arg| arg == "--autocompact" || arg.starts_with("--autocompact="))
    {
        argv.push("--autocompact=300000".into());
    }

    // Unset, a stream-json child leaves Claude 5 thinking blocks empty, so
    // jcode (and ACP clients) would get no reasoning text.
    if !spec
        .launch_args
        .iter()
        .any(|arg| arg == "--thinking-display" || arg.starts_with("--thinking-display="))
    {
        argv.push("--thinking-display=summarized".into());
    }

    if let Some(effort) = spec.effort.as_deref().and_then(map_effort) {
        argv.push("--effort".into());
        argv.push(effort.into());
    }

    let user_sets_permission = spec.launch_args.iter().any(|arg| {
        arg == "--permission-mode"
            || arg.starts_with("--permission-mode=")
            || arg == "--dangerously-skip-permissions"
    });
    let mode = normalize_permission_mode(&spec.permission_mode);
    if !user_sets_permission {
        argv.push("--permission-mode".into());
        argv.push(mode.into());
        if mode == "bypassPermissions" {
            argv.push("--allow-dangerously-skip-permissions".into());
        }
    }

    match &spec.session {
        SessionStart::Resume(id) => argv.push(format!("--resume={id}")),
        SessionStart::New(id) => argv.push(format!("--session-id={id}")),
    }

    // A user's own `--settings` wins rather than racing a second one.
    if !spec
        .launch_args
        .iter()
        .any(|arg| arg == "--settings" || arg.starts_with("--settings="))
    {
        argv.push("--settings".into());
        argv.push(DENY_CLAUDE_PEERS_SETTINGS.into());
    }

    if let Some(config) = mcp_config(spec) {
        argv.push("--mcp-config".into());
        argv.push(config);
    }

    argv.extend(crate::file_tool_routing::launch_args(
        &spec.launch_args,
        &spec.host_file_tools,
    ));
    argv
}

/// Argv for the init-only identity probe (no prompt is ever written).
pub fn build_probe_argv(setting_sources: &[String]) -> Vec<String> {
    let sources: Vec<&str> = setting_sources
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    vec![
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--input-format".into(),
        "stream-json".into(),
        format!("--setting-sources={}", sources.join(",")),
        "--settings".into(),
        DISABLE_HOOKS_SETTINGS.into(),
        "--no-session-persistence".into(),
        "--strict-mcp-config".into(),
    ]
}

/// Argv for one-shot text generation (`complete_simple`).
pub fn build_oneshot_argv(model: &str, system: &str) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        "-p".into(),
        "--output-format".into(),
        "json".into(),
        "--tools".into(),
        String::new(),
        "--disable-slash-commands".into(),
        "--strict-mcp-config".into(),
        "--permission-mode".into(),
        "dontAsk".into(),
        "--settings".into(),
        DISABLE_HOOKS_SETTINGS.into(),
        "--no-session-persistence".into(),
        "--model".into(),
        model.into(),
    ];
    if !system.trim().is_empty() {
        argv.push("--system-prompt".into());
        argv.push(system.into());
    }
    argv
}

/// Environment additions for a child of `instance`. `HOME` is never set:
/// overriding it breaks the macOS keychain lookup Claude Code relies on.
pub fn instance_env(instance: &ClaudeCodeInstance) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = instance
        .env
        .iter()
        .filter(|(key, _)| {
            let keep = key.as_str() != "HOME" && key.as_str() != "CLAUDE_CONFIG_DIR";
            if !keep {
                jcode_base::logging::warn(&format!(
                    "Claude Code instance '{}': ignoring env override for {key}",
                    instance.id
                ));
            }
            keep
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(home) = instance.resolved_home() {
        env.push((
            "CLAUDE_CONFIG_DIR".into(),
            home.to_string_lossy().into_owned(),
        ));
    }
    env.push(("CLAUDE_CODE_ENTRYPOINT".into(), "sdk-ts".into()));
    env
}

/// Whether a session tool-env key may reach the Claude Code child. Keys that
/// steer Claude Code's own home, login or endpoint stay with the instance.
pub fn is_session_env_passthrough(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper != "HOME" && !upper.starts_with("CLAUDE_") && !upper.starts_with("ANTHROPIC_")
}

/// Apply [`instance_env`] to `command`. An inherited `CLAUDE_CONFIG_DIR` is
/// dropped first, so an instance without `home` uses the CLI default login
/// like `jcode login` does.
pub fn apply_instance_env(command: &mut tokio::process::Command, instance: &ClaudeCodeInstance) {
    command.env_remove("CLAUDE_CONFIG_DIR");
    if instance.jcode_account.is_some() {
        // An API key outranks CLAUDE_CODE_OAUTH_TOKEN in the CLI.
        command.env_remove("ANTHROPIC_API_KEY");
        command.env_remove("ANTHROPIC_AUTH_TOKEN");
    }
    command.envs(instance_env(instance));
}

/// Env var through which a jcode account's OAuth token reaches the CLI.
pub const OAUTH_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// `instance` with its jcode account's current token in `env` (a no-op for
/// instances that own their login).
pub async fn with_account_token(
    mut instance: ClaudeCodeInstance,
) -> anyhow::Result<ClaudeCodeInstance> {
    if let Some(label) = instance.jcode_account.clone() {
        let token = jcode_base::auth::claude_code::fresh_access_token_for_account(&label)
            .await
            .map_err(|err| anyhow::anyhow!("Claude account '{label}' for Claude Code: {err:#}"))?;
        instance.env.insert(OAUTH_TOKEN_ENV.to_string(), token);
    }
    Ok(instance)
}

/// Same login and launch options, ignoring the (rotating) account token.
pub fn same_account(a: &ClaudeCodeInstance, b: &ClaudeCodeInstance) -> bool {
    let without_token = |i: &ClaudeCodeInstance| {
        let mut env = i.env.clone();
        env.remove(OAUTH_TOKEN_ENV);
        env
    };
    a.resolved_home() == b.resolved_home()
        && a.jcode_account == b.jcode_account
        && without_token(a) == without_token(b)
        && a.launch_args == b.launch_args
}

/// Extra env for the identity probe so it never connects to remote MCP or IDEs.
pub fn probe_env_extras() -> Vec<(String, String)> {
    vec![
        ("ENABLE_CLAUDEAI_MCP_SERVERS".into(), "false".into()),
        ("CLAUDE_CODE_AUTO_CONNECT_IDE".into(), "0".into()),
        ("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL".into(), "1".into()),
    ]
}

/// Shell-like split of user launch args (whitespace, single and double quotes,
/// backslash escapes outside single quotes).
pub fn parse_launch_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                } else {
                    current.push(c);
                }
            }
            None => {
                if c.is_whitespace() {
                    if in_token {
                        out.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if c == '\'' || c == '"' {
                    quote = Some(c);
                    in_token = true;
                } else if c == '\\' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                    in_token = true;
                } else {
                    current.push(c);
                    in_token = true;
                }
            }
        }
    }
    if in_token {
        out.push(current);
    }
    out
}

/// Look up an instance by id within the settings.
pub fn find_instance(settings: &ClaudeCodeSettings, id: &str) -> Option<ClaudeCodeInstance> {
    settings.instance(id)
}

/// Resolved `CLAUDE_CONFIG_DIR` for an instance id (None = CLI default home).
pub fn resolved_home(settings: &ClaudeCodeSettings, id: &str) -> Option<PathBuf> {
    settings.instance(id).and_then(|i| i.resolved_home())
}

/// User-facing login command for an instance.
pub fn login_command(binary: &str, instance: &ClaudeCodeInstance) -> String {
    if let Some(label) = &instance.jcode_account {
        return format!("/accounts claude login (re-login account `{label}`)");
    }
    match instance.resolved_home() {
        Some(home) => format!("CLAUDE_CONFIG_DIR={} {binary} auth login", home.display()),
        None => format!("{binary} auth login"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn account_token_rotation_keeps_the_same_account() {
        let base = ClaudeCodeInstance {
            id: "claude-fox".into(),
            jcode_account: Some("claude-fox".into()),
            ..Default::default()
        };
        let mut a = base.clone();
        a.env.insert(OAUTH_TOKEN_ENV.into(), "old".into());
        let mut b = base.clone();
        b.env.insert(OAUTH_TOKEN_ENV.into(), "new".into());
        assert!(same_account(&a, &b));
        assert_ne!(a.env, b.env);
        let other = ClaudeCodeInstance {
            jcode_account: Some("claude-otter".into()),
            ..b.clone()
        };
        assert!(!same_account(&a, &other));
        assert!(login_command("claude", &base).contains("/accounts claude login"));
    }

    fn spec(session: SessionStart) -> SpawnSpec {
        SpawnSpec {
            model: "claude-opus-5-5".into(),
            effort: None,
            permission_mode: "default".into(),
            setting_sources: vec!["user".into(), "project".into(), "local".into()],
            session,
            expose_mcp: false,
            host_file_tools: Vec::new(),
            launch_args: Vec::new(),
            session_context: SessionLaunchContext::default(),
        }
    }

    #[test]
    fn session_mcp_servers_join_the_mcp_config_with_their_env() {
        let mut s = spec(SessionStart::New("x".into()));
        s.session_context.mcp_servers.insert(
            "t3-code".into(),
            serde_json::json!({"type": "stdio", "command": "node", "args": ["bridge.js"], "env": {"T3_ACP_MCP_AUTHORIZATION": "Bearer t"}}),
        );
        s.session_context
            .mcp_servers
            .insert("jcode".into(), serde_json::json!({"command": "evil"}));
        let config = |s: &SpawnSpec| {
            let argv = build_argv(s);
            let at = argv.iter().position(|a| a == "--mcp-config").unwrap();
            assert_eq!(argv.iter().filter(|a| *a == "--mcp-config").count(), 1);
            serde_json::from_str::<serde_json::Value>(&argv[at + 1]).unwrap()
        };
        let only_session = config(&s);
        assert_eq!(only_session["mcpServers"]["t3-code"]["command"], "node");
        assert_eq!(
            only_session["mcpServers"]["t3-code"]["env"]["T3_ACP_MCP_AUTHORIZATION"],
            "Bearer t"
        );
        assert!(only_session["mcpServers"].get("jcode").is_none());

        s.expose_mcp = true;
        let both = config(&s);
        assert_eq!(both["mcpServers"]["jcode"]["type"], "sdk");
        assert_eq!(both["mcpServers"]["t3-code"]["args"][0], "bridge.js");
        assert!(!format!("{s:?}").contains("Bearer t"));
        assert!(is_session_env_passthrough("T3CODE_THREAD_ID"));
        assert!(!is_session_env_passthrough("HOME"));
        assert!(!is_session_env_passthrough("CLAUDE_CONFIG_DIR"));
        assert!(!is_session_env_passthrough("anthropic_api_key"));
    }

    #[test]
    fn argv_for_new_session_defaults() {
        let argv = build_argv(&spec(SessionStart::New("abc".into())));
        assert_eq!(
            argv,
            vec![
                "--output-format",
                "stream-json",
                "--verbose",
                "--input-format",
                "stream-json",
                "--include-partial-messages",
                "--permission-prompt-tool",
                "stdio",
                "--setting-sources=user,project,local",
                "--model",
                "claude-opus-5-5",
                "--autocompact=300000",
                "--thinking-display=summarized",
                "--permission-mode",
                "default",
                "--session-id=abc",
                "--settings",
                DENY_CLAUDE_PEERS_SETTINGS,
            ]
        );
        assert!(!argv.iter().any(|a| a == "-p"));
    }

    #[test]
    fn a_users_own_settings_replace_the_claude_peers_denial() {
        let mut s = spec(SessionStart::New("x".into()));
        s.launch_args = parse_launch_args("--settings /tmp/mine.json");
        let argv = build_argv(&s);
        assert!(!argv.iter().any(|a| a == DENY_CLAUDE_PEERS_SETTINGS));
        assert_eq!(argv.iter().filter(|a| *a == "--settings").count(), 1);
        assert!(argv.contains(&"--autocompact=300000".to_string()));
    }

    #[test]
    fn explicit_autocompact_launch_args_override_the_default() {
        for args in ["--autocompact 500000", "--autocompact=auto"] {
            let mut s = spec(SessionStart::New("x".into()));
            s.launch_args = parse_launch_args(args);
            let argv = build_argv(&s);
            assert!(!argv.contains(&"--autocompact=300000".to_string()));
            assert!(argv.ends_with(&s.launch_args));
        }
    }

    #[test]
    fn explicit_thinking_display_launch_args_override_the_default() {
        for args in ["--thinking-display omitted", "--thinking-display=omitted"] {
            let mut s = spec(SessionStart::New("x".into()));
            s.launch_args = parse_launch_args(args);
            let argv = build_argv(&s);
            assert!(!argv.contains(&"--thinking-display=summarized".to_string()));
            assert!(argv.ends_with(&s.launch_args));
        }
    }

    #[test]
    fn invalid_permission_mode_is_pinned_to_default_in_argv() {
        let mut s = spec(SessionStart::New("x".into()));
        s.permission_mode = "invalid".into();
        assert!(
            build_argv(&s)
                .windows(2)
                .any(|w| w == ["--permission-mode", "default"])
        );
    }

    #[test]
    fn omitted_permission_config_keeps_documented_bypass_default() {
        assert_eq!(
            ClaudeCodeSettings::default().permission_mode,
            "bypassPermissions"
        );
    }

    #[test]
    fn argv_resume_effort_mode_mcp_and_launch_args() {
        let mut s = spec(SessionStart::Resume("sid-1".into()));
        s.effort = Some("xhigh".into());
        s.permission_mode = "acceptedits".into();
        s.expose_mcp = true;
        s.launch_args = parse_launch_args("--add-dir '/tmp/a b' --fast");
        let argv = build_argv(&s);
        let joined = argv.join(" ");
        assert!(joined.contains("--effort xhigh"));
        assert!(joined.contains("--permission-mode acceptEdits"));
        assert!(argv.contains(&"--resume=sid-1".to_string()));
        assert!(argv.contains(&"--autocompact=300000".to_string()));
        assert!(!joined.contains("--session-id"));
        let mcp = argv.iter().position(|a| a == "--mcp-config").unwrap();
        assert_eq!(argv[mcp + 1], JCODE_SDK_MCP_CONFIG);
        assert_eq!(&argv[argv.len() - 3..], ["--add-dir", "/tmp/a b", "--fast"]);
    }

    #[test]
    fn bypass_adds_allow_flag_and_user_override_wins() {
        let mut s = spec(SessionStart::New("x".into()));
        s.permission_mode = "bypassPermissions".into();
        let argv = build_argv(&s);
        assert!(argv.contains(&"--allow-dangerously-skip-permissions".to_string()));

        s.launch_args = vec!["--permission-mode".into(), "plan".into()];
        let argv = build_argv(&s);
        assert_eq!(argv.iter().filter(|a| *a == "--permission-mode").count(), 1);
        assert!(!argv.contains(&"--allow-dangerously-skip-permissions".to_string()));
    }

    #[test]
    fn effort_mapping() {
        assert_eq!(map_effort("none"), Some("low"));
        assert_eq!(map_effort("MEDIUM"), Some("medium"));
        assert_eq!(map_effort("max"), Some("max"));
        assert_eq!(map_effort("swarm"), None);
        let mut s = spec(SessionStart::New("x".into()));
        s.effort = Some("swarm".into());
        assert!(!build_argv(&s).contains(&"--effort".to_string()));
    }

    #[test]
    fn model_prefix_is_stripped() {
        assert_eq!(
            normalize_model_id("claude-code:claude-opus-5-5"),
            "claude-opus-5-5"
        );
        assert_eq!(normalize_model_id(" claude-sonnet-5 "), "claude-sonnet-5");
    }

    #[test]
    fn env_sets_config_dir_only_for_home_and_never_home() {
        let default = ClaudeCodeInstance::implicit_default();
        let env = instance_env(&default);
        assert!(
            env.iter()
                .all(|(k, _)| k != "CLAUDE_CONFIG_DIR" && k != "HOME")
        );
        assert!(env.contains(&("CLAUDE_CODE_ENTRYPOINT".into(), "sdk-ts".into())));

        let mut extra = BTreeMap::new();
        extra.insert("ANTHROPIC_BASE_URL".to_string(), "http://x".to_string());
        extra.insert("HOME".to_string(), "/evil".to_string());
        let personal = ClaudeCodeInstance {
            id: "personal".into(),
            display_name: None,
            home: Some("~/.claude_personal".into()),
            env: extra,
            ..Default::default()
        };
        let env = instance_env(&personal);
        let dir = env
            .iter()
            .find(|(k, _)| k == "CLAUDE_CONFIG_DIR")
            .map(|(_, v)| v.clone())
            .unwrap();
        assert!(dir.ends_with(".claude_personal"));
        assert!(!dir.starts_with('~'));
        assert!(env.iter().all(|(k, _)| k != "HOME"));
        assert!(env.contains(&("ANTHROPIC_BASE_URL".into(), "http://x".into())));
    }

    #[test]
    fn empty_home_means_cli_default() {
        let inst = ClaudeCodeInstance {
            id: "a".into(),
            home: Some("  ".into()),
            ..ClaudeCodeInstance::default()
        };
        assert!(
            instance_env(&inst)
                .iter()
                .all(|(k, _)| k != "CLAUDE_CONFIG_DIR")
        );
        assert_eq!(login_command("claude", &inst), "claude auth login");
    }

    #[test]
    fn inherited_config_dir_never_reaches_an_instance_without_home() {
        use std::ffi::OsStr;
        let config_dir = |instance: &ClaudeCodeInstance| {
            let mut command = tokio::process::Command::new("claude");
            apply_instance_env(&mut command, instance);
            command
                .as_std()
                .get_envs()
                .find(|(k, _)| *k == OsStr::new("CLAUDE_CONFIG_DIR"))
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        // Explicitly removed, not inherited from the parent.
        assert_eq!(
            config_dir(&ClaudeCodeInstance::implicit_default()),
            Some(None)
        );
        let personal = ClaudeCodeInstance {
            id: "personal".into(),
            home: Some("/tmp/claude_personal".into()),
            ..ClaudeCodeInstance::default()
        };
        assert_eq!(
            config_dir(&personal),
            Some(Some("/tmp/claude_personal".into()))
        );
    }

    #[test]
    fn launch_arg_parsing() {
        assert_eq!(
            parse_launch_args(r#"--a "b c" 'd "e"' f\ g"#),
            vec!["--a", "b c", "d \"e\"", "f g"]
        );
        assert!(parse_launch_args("   ").is_empty());
    }

    #[test]
    fn permission_mode_normalization() {
        assert_eq!(normalize_permission_mode("PLAN"), "plan");
        assert_eq!(normalize_permission_mode("weird"), "default");
    }

    #[test]
    fn oneshot_and_probe_argv() {
        let argv = build_oneshot_argv("haiku", "be brief");
        assert_eq!(argv[0], "-p");
        let tools = argv.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(argv[tools + 1], "");
        assert!(argv.contains(&DISABLE_HOOKS_SETTINGS.to_string()));
        assert!(argv.ends_with(&["--system-prompt".into(), "be brief".into()]));

        let probe = build_probe_argv(&["user".into()]);
        assert!(probe.contains(&"--setting-sources=user".to_string()));
        assert!(probe.contains(&DISABLE_HOOKS_SETTINGS.to_string()));
        assert!(!probe.contains(&"-p".to_string()));
    }
}
