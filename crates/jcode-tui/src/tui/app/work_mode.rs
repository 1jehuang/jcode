use super::{App, DisplayMessage};

pub(super) fn is_terminal_error(message: &str) -> bool {
    message.starts_with("Multi-Agent stopped: ")
        || message.starts_with("Multi-Agent blocked: ")
        || message.starts_with("Multi-Agent incomplete: ")
}

pub(super) fn progress_notice(phase: &str) -> Option<String> {
    let parts = phase.split(" · ").collect::<Vec<_>>();
    if parts.len() < 4 {
        return None;
    }
    let activity = parts[0].strip_prefix("Lead ")?;
    if activity.is_empty() || activity.chars().any(char::is_control) {
        return None;
    }
    let running: usize = parts[2].strip_suffix(" running")?.parse().ok()?;
    let review: usize = parts[3].strip_suffix(" review")?.parse().ok()?;
    let route = parts[1];
    let mut out = format!("Lead {activity} · {running} running · {review} review");
    for extra in &parts[4..] {
        if let Some(count) = extra.strip_suffix(" handoff").and_then(|s| s.parse::<usize>().ok()) {
            out.push_str(&format!(" · {count} handoff"));
        } else if let Some(count) = extra.strip_suffix(" cooldown").and_then(|s| s.parse::<usize>().ok()) {
            out.push_str(&format!(" · {count} cooldown"));
        }
    }
    if !route.trim().is_empty() && !route.chars().any(char::is_control) {
        out.push_str(&format!(" · {route}"));
    }
    Some(out)
}

pub(super) fn stop_terminal_recovery(app: &mut App, message: &str) {
    app.restore_terminal_remote_retry_input();
    app.clear_pending_remote_retry();
    super::commands::disable_auto_poke(app);
    app.overnight_auto_poke = None;
    app.set_status_notice(if message.starts_with("Multi-Agent blocked: ") {
        "Multi-Agent blocked · /mode status"
    } else if message.starts_with("Multi-Agent incomplete: ") {
        "Multi-Agent incomplete · /mode status"
    } else {
        "Multi-Agent stopped · /mode status"
    });
}

/// Preserve exact route specs containing spaces, e.g. OpenRouter provider names.
/// Double-quoted arguments use JSON string escaping. Unquoted words are literal.
pub(super) fn args(input: &str) -> Option<Result<Vec<String>, &'static str>> {
    let (command, mut rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    if !matches!(command, "/work-mode" | "/mode") {
        return None;
    }
    let mut args = Vec::new();
    while !rest.trim_start().is_empty() {
        rest = rest.trim_start();
        if rest.starts_with('"') {
            let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<String>();
            let Some(Ok(arg)) = stream.next() else {
                return Some(Err(
                    "Use double quotes around route selectors containing spaces.",
                ));
            };
            rest = &rest[stream.byte_offset()..];
            if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
                return Some(Err("Separate /work-mode arguments with spaces."));
            }
            args.push(arg);
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            args.push(rest[..end].into());
            rest = &rest[end..];
        }
    }
    Some(Ok(args))
}

pub(super) fn execute_args(app: &mut App, args: &[String]) {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    // Most commands don't need catalog data. A connected remote session
    // handles this on the daemon using its own catalog and credentials.
    let selectors = if matches!(
        args.as_slice(),
        ["routes", ..]
            | [
                "set",
                "lead" | "worker-pool" | "worker_pool" | "fallback-leads" | "fallback_leads",
                ..
            ]
    ) {
        crate::config::Config::work_mode_catalog_selectors(&app.provider.model_routes())
    } else {
        Vec::new()
    };
    let result = crate::config::Config::work_mode_command(&args, &selectors);
    let message = match result {
        Ok(message) => {
            if matches!(args.as_slice(), ["single" | "multi" | "team"]) {
                app.set_status_notice(format!("Work mode → {}", args[0]));
            }
            DisplayMessage::system(message)
        }
        Err(error) => DisplayMessage::error(format!("Work mode: {error}")),
    };
    app.push_display_message(message);
}

pub(super) fn handle(app: &mut App, input: &str) -> bool {
    let Some(args) = args(input) else {
        return false;
    };
    match args {
        Ok(args) if args.is_empty() => {
            app.open_work_mode_picker();
        }
        Ok(args) => execute_args(app, &args),
        Err(error) => app.push_display_message(DisplayMessage::error(format!("Work mode: {error}"))),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_preserve_quoted_model_routes() {
        assert!(args("/work-mode-extra").is_none());
        assert!(args("/mode-extra").is_none());
        assert_eq!(args("/work-mode").unwrap().unwrap(), Vec::<String>::new());
        assert_eq!(args("/mode").unwrap().unwrap(), Vec::<String>::new());
        assert_eq!(args("/mode multi").unwrap().unwrap(), ["multi"]);
        assert_eq!(
            args(r#"/work-mode set worker-pool "org/model@Provider Name" copilot:future"#)
                .unwrap()
                .unwrap(),
            [
                "set",
                "worker-pool",
                "org/model@Provider Name",
                "copilot:future"
            ]
        );
        assert!(
            args(r#"/work-mode set lead "unterminated"#)
                .unwrap()
                .is_err()
        );
        assert!(
            args(r#"/work-mode set lead "route"extra"#)
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn registered_work_mode_help_is_handled_without_a_turn() {
        let mut app = super::super::tests::create_test_app();
        assert!(super::super::registered_command_names().any(|name| name == "/work-mode"));
        assert!(super::super::registered_command_names().any(|name| name == "/mode"));
        assert!(super::super::commands_dispatch::dispatch_local_command(
            &mut app,
            "/work-mode help"
        ));
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("Adaptive Multi-Agent")
        );
        assert!(!app.is_processing && !app.pending_turn);
    }

    #[test]
    fn bare_work_mode_and_mode_open_interactive_picker() {
        let mut app = super::super::tests::create_test_app();
        assert!(super::super::commands_dispatch::dispatch_local_command(
            &mut app,
            "/mode"
        ));
        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("/mode should open work-mode picker");
        assert!(picker.is_work_mode_menu_picker());
        assert!(picker.entries.iter().any(|entry| entry.name == "Run status"));
        assert!(!app.is_processing && !app.pending_turn);

        app.open_work_mode_setting_picker(crate::tui::WorkModeSettingTarget::Profile);
        let sub_picker = app
            .inline_interactive_state
            .as_ref()
            .expect("profile setting should open sub-picker");
        assert!(sub_picker.is_work_mode_menu_picker());
        assert!(sub_picker.entries.iter().any(|entry| entry.name == "balanced"));

        app.open_work_mode_setting_picker(crate::tui::WorkModeSettingTarget::Lead);
        let route_picker = app
            .inline_interactive_state
            .as_ref()
            .expect("lead setting should open route picker");
        assert!(route_picker.is_work_mode_route_picker());
        assert!(
            route_picker
                .entries
                .iter()
                .any(|entry| entry.name == "use current session model")
        );
    }

    #[test]
    fn work_mode_and_mode_provide_argument_completions() {
        let app = super::super::tests::create_test_app();
        assert!(super::super::App::command_accepts_args("/work-mode"));
        assert!(super::super::App::command_accepts_args("/mode"));

        let top = app.get_suggestions_for("/mode ");
        assert!(top.iter().any(|(cmd, _)| cmd == "/mode multi"));
        assert!(top.iter().any(|(cmd, _)| cmd == "/mode single"));
        assert!(top.iter().any(|(cmd, _)| cmd == "/mode team"));

        let profile = app.get_suggestions_for("/work-mode set profile ");
        assert!(profile.iter().any(|(cmd, _)| cmd == "/work-mode set profile balanced"));
        assert!(profile.iter().any(|(cmd, _)| cmd == "/work-mode set profile quality"));
    }

    #[test]
    fn progress_notice_surfaces_handoff_and_cooldown_counters() {
        assert_eq!(
            progress_notice("Lead reviewing · openai-oauth:gpt-5.4 · 1 running · 2 review · 1 handoff · 1 cooldown").as_deref(),
            Some("Lead reviewing · 1 running · 2 review · 1 handoff · 1 cooldown · openai-oauth:gpt-5.4")
        );
        assert_eq!(
            progress_notice("Lead coding · claude-oauth:claude-opus-4-6 · 0 running · 0 review").as_deref(),
            Some("Lead coding · 0 running · 0 review · claude-oauth:claude-opus-4-6")
        );
        assert!(progress_notice("Connecting...").is_none());
    }

    #[test]
    fn incomplete_work_mode_turns_do_not_trigger_provider_retry() {
        assert!(is_terminal_error("Multi-Agent blocked: rate limit requires a new account"));
        assert!(is_terminal_error("Multi-Agent incomplete: build failed (exit 2)"));
        assert!(is_terminal_error("Multi-Agent stopped: provider unavailable"));
        assert!(!is_terminal_error("provider unavailable"));
    }
}
