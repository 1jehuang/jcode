use super::{App, DisplayMessage};

pub(super) fn is_terminal_error(message: &str) -> bool {
    message.starts_with("Multi-Agent stopped: ")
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
    let mut out = format!("Lead {activity} · {running} running · {review} review");
    for extra in &parts[4..] {
        if let Some(count) = extra.strip_suffix(" handoff").and_then(|s| s.parse::<usize>().ok()) {
            out.push_str(&format!(" · {count} handoff"));
        } else if let Some(count) = extra.strip_suffix(" cooldown").and_then(|s| s.parse::<usize>().ok()) {
            out.push_str(&format!(" · {count} cooldown"));
        }
    }
    Some(out)
}

pub(super) fn stop_terminal_recovery(app: &mut App) {
    app.restore_terminal_remote_retry_input();
    app.clear_pending_remote_retry();
    super::commands::disable_auto_poke(app);
    app.overnight_auto_poke = None;
    app.set_status_notice("Multi-Agent stopped");
}

/// Preserve exact route specs containing spaces, e.g. OpenRouter provider names.
/// Double-quoted arguments use JSON string escaping. Unquoted words are literal.
pub(super) fn args(input: &str) -> Option<Result<Vec<String>, &'static str>> {
    let (command, mut rest) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    if command != "/work-mode" {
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

pub(super) fn handle(app: &mut App, input: &str) -> bool {
    let Some(args) = args(input) else {
        return false;
    };
    let result = args.map_err(anyhow::Error::msg).and_then(|args| {
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        // Most commands don't need catalog data. A connected remote session
        // handles this on the daemon using its own catalog and credentials.
        let selectors = if matches!(
            args.as_slice(),
            ["routes"]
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
        crate::config::Config::work_mode_command(&args, &selectors)
    });
    let message = match result {
        Ok(message) => DisplayMessage::system(message),
        Err(error) => DisplayMessage::error(format!("Work mode: {error}")),
    };
    app.push_display_message(message);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_preserve_quoted_model_routes() {
        assert!(args("/work-mode-extra").is_none());
        assert_eq!(args("/work-mode").unwrap().unwrap(), Vec::<String>::new());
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
        assert!(super::super::commands_dispatch::dispatch_local_command(
            &mut app,
            "/work-mode help"
        ));
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("multi is opt-in")
        );
        assert!(!app.is_processing && !app.pending_turn);
    }

    #[test]
    fn progress_notice_surfaces_handoff_and_cooldown_counters() {
        assert_eq!(
            progress_notice("Lead reviewing · openai-oauth:gpt-5.4 · 1 running · 2 review · 1 handoff · 1 cooldown").as_deref(),
            Some("Lead reviewing · 1 running · 2 review · 1 handoff · 1 cooldown")
        );
        assert_eq!(
            progress_notice("Lead coding · claude-oauth:claude-opus-4-6 · 0 running · 0 review").as_deref(),
            Some("Lead coding · 0 running · 0 review")
        );
        assert!(progress_notice("Connecting...").is_none());
    }
}
