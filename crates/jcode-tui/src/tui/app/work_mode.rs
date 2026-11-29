use super::{App, DisplayMessage};

pub(super) fn is_terminal_error(message: &str) -> bool {
    message.starts_with("Multi-Agent stopped: ")
        || message.starts_with("Multi-Agent blocked: ")
        || message.starts_with("Multi-Agent incomplete: ")
        || message.starts_with("Auto Mode stopped: ")
        || message.starts_with("Auto Mode blocked: ")
        || message.starts_with("Auto Mode incomplete: ")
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
    app.set_status_notice(if message.starts_with("Multi-Agent blocked: ") || message.starts_with("Auto Mode blocked: ") {
        "Work Mode blocked · /mode status"
    } else if message.starts_with("Multi-Agent incomplete: ") || message.starts_with("Auto Mode incomplete: ") {
        "Work Mode incomplete · /mode status"
    } else {
        "Work Mode stopped · /mode status"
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

fn one_line(text: &str) -> String {
    text.replace(['\t', '\n'], " ")
}

fn short_route_label(route: &str) -> String {
    let trimmed = route.trim();
    if let Some((left, model)) = trimmed.rsplit_once(':')
        && !model.is_empty()
    {
        if let Some((provider, _)) = left.split_once("::")
            && !provider.is_empty()
        {
            return one_line(&format!("{model} ({provider})"));
        }
        return one_line(model);
    }
    one_line(trimmed)
}

fn format_gate_status(status: &str, exit: Option<i64>, background: Option<&str>) -> String {
    match status {
        "passed" => "passed".into(),
        "failed" => exit.map_or_else(|| "failed".into(), |code| format!("failed (exit {code})")),
        "running" => background.map_or_else(
            || "running".into(),
            |id| format!("running (bg {id})"),
        ),
        "missing_exit_code" => "no exit code; rerun".into(),
        _ => "unverified".into(),
    }
}

fn current_session_lead_label(app: &App) -> Option<String> {
    let model = app.provider_model();
    let model = model.trim();
    if model.is_empty() || model == "connecting to server…" {
        return None;
    }
    let provider = app.provider_name();
    let provider = provider.trim();
    if provider.is_empty() {
        Some(one_line(model))
    } else {
        Some(one_line(&format!("{model} ({provider})")))
    }
}

fn format_work_mode_settings_card(
    settings: &crate::config::WorkModeConfig,
    current_lead: Option<&str>,
    selected_mode: Option<&str>,
    selection_reason: Option<&str>,
    has_run: bool,
) -> (String, String) {
    let header = match settings.mode {
        crate::config::WorkMode::Auto => match selected_mode {
            Some(active_mode) => format!("*ok\tauto ({active_mode}) · {}", settings.profile),
            None => format!("*ok\tauto · {}", settings.profile),
        },
        crate::config::WorkMode::Multi => format!("*ok\tmulti · {}", settings.profile),
        crate::config::WorkMode::Team => format!("*ok\tteam · {}", settings.profile),
        crate::config::WorkMode::Single => "*none\tsingle".to_string(),
    };
    let mode_marker = if matches!(settings.mode, crate::config::WorkMode::Single) {
        ':'
    } else {
        '+'
    };
    let lead = settings
        .lead
        .as_deref()
        .map(short_route_label)
        .or_else(|| current_lead.map(ToOwned::to_owned))
        .unwrap_or_else(|| "current session model".into());
    let fallbacks = if settings.fallback_leads.is_empty() {
        "none".to_string()
    } else {
        settings
            .fallback_leads
            .iter()
            .map(|r| short_route_label(r))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let workers = if settings.worker_pool.is_empty() {
        "eligible catalog routes (auto)".to_string()
    } else {
        settings
            .worker_pool
            .iter()
            .map(|r| short_route_label(r))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let tokens = settings
        .max_worker_tokens
        .map_or_else(|| "unlimited".to_string(), |v| v.to_string());
    let escalation = if settings.allow_escalation { "on" } else { "off" };
    let dynamic_sw = if settings.dynamic_switching { "on" } else { "off" };

    let mut lines = vec![
        header,
        format!("{mode_marker} Mode\t{}", settings.mode),
    ];
    if settings.mode == crate::config::WorkMode::Auto {
        let active = selected_mode.unwrap_or("adaptive (pending task)");
        if let Some(reason) = selection_reason.filter(|r| !r.is_empty()) {
            lines.push(format!(": Selected\t{active} — {}", one_line(reason)));
        } else {
            lines.push(format!(": Selected\t{active}"));
        }
    }
    lines.extend([
        format!(
            ": Profile\t{} · {} routing · {} direct · dynamic {dynamic_sw}",
            settings.profile, settings.routing, settings.direct
        ),
        format!(": Lead\t{lead}"),
        format!(": Fallbacks\t{fallbacks}"),
        format!(": Workers\t{workers}"),
        format!(
            ": Concurrency\tmax {} · retries {} · handoffs {}",
            settings.max_workers, settings.retries, settings.max_handoffs
        ),
        format!(
            ": Turn budget\t{} requests · {tokens} tokens",
            settings.max_worker_turns
        ),
        format!(": Billing\t{} · escalation {escalation}", settings.billing),
    ]);
    lines.extend(settings.worker_substitutes.iter().map(|(source, target)| {
        format!(": Worker substitute\t{} → {}", short_route_label(source), short_route_label(target))
    }));
    if !has_run {
        lines.push(String::new());
        lines.push("- No Work Mode run recorded yet in this session.".to_string());
    }
    ("Work Mode".to_string(), lines.join("\n"))
}

fn format_work_mode_run_card(
    app: &App,
    execution: Option<&serde_json::Value>,
    active: bool,
) -> Option<(String, String)> {
    let lead = execution
        .and_then(|ex| ex["lead"].as_str())
        .filter(|s| !s.is_empty())
        .or(app.work_mode_lead_route.as_deref())
        .filter(|s| !s.is_empty());
    let tasks = execution
        .and_then(|ex| ex["tasks"].as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let gates = execution
        .and_then(|ex| ex["quality_gates"].as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if lead.is_none() && tasks.is_empty() && gates.is_empty() && app.work_mode_members.is_empty() {
        return None;
    }

    let activity = execution
        .and_then(|ex| ex["activity"].as_str())
        .or(app.work_mode_activity.as_deref())
        .unwrap_or("unknown");
    let blocked = execution.and_then(|ex| ex["blocked"].as_bool()).unwrap_or(false);
    let finished = execution.and_then(|ex| ex["finished"].as_bool()).unwrap_or(false);
    let incomplete = execution.and_then(|ex| ex["incomplete"].as_str());
    let is_active = active || !app.work_mode_members.is_empty();

    let header = if blocked {
        "*crit\tblocked".to_string()
    } else if finished {
        "*ok\tverified".to_string()
    } else if incomplete.is_some() {
        "*warn\tincomplete".to_string()
    } else if is_active {
        format!("*busy\tactive · {}", one_line(activity))
    } else {
        format!("*none\t{}", one_line(activity))
    };

    let mut lines = vec![header];
    if let Some(lead_route) = lead {
        let marker = if is_active || finished { '+' } else { ':' };
        lines.push(format!(
            "{marker} Lead\t{} ({})",
            short_route_label(lead_route),
            one_line(activity)
        ));
    }

    if let Some(ex) = execution {
        if let Some(auto) = ex.get("auto").filter(|v| !v.is_null()) {
            let sel = auto["selected_mode"].as_str().unwrap_or("single");
            let reason = auto["selection_reason"].as_str().unwrap_or("");
            let basis = auto["estimation_basis"].as_str().unwrap_or("heuristic");
            let est_time_ms = auto["estimated_time_ms"].as_u64().unwrap_or(0);
            let est_cost = auto["estimated_cost_micros"]
                .as_u64()
                .map_or_else(|| "unknown".to_string(), |m| format!("${:.4}", (m as f64) / 1_000_000.0));
            let quota_sum = auto["known_quota_summary"].as_str().unwrap_or("unknown");
            lines.push(format!(
                "+ Auto mode\t{sel} — {}",
                one_line(reason)
            ));
            lines.push(format!(
                ": Estimate ({basis})\tcost {est_cost} · time ~{est_time_ms}ms · quota {}",
                one_line(quota_sum)
            ));
            if let Some(transitions) = auto["transitions"].as_array() {
                for tr in transitions {
                    let from = tr["from"].as_str().unwrap_or("?");
                    let to = tr["to"].as_str().unwrap_or("?");
                    let cp = tr["checkpoint"].as_str().unwrap_or("checkpoint");
                    let tasks_kept = tr["preserved_tasks"].as_u64().unwrap_or(0);
                    let gates_kept = tr["preserved_gates"].as_u64().unwrap_or(0);
                    lines.push(format!(
                        ": Transition\t{from} -> {to} ({cp}; kept {tasks_kept} tasks, {gates_kept} gates)"
                    ));
                }
            }
        } else if let Some(sel) = app.work_mode_selected_mode.as_deref() {
            let reason = app.work_mode_selection_reason.as_deref().unwrap_or("");
            lines.push(format!("+ Auto mode\t{sel} — {}", one_line(reason)));
        }
        if let Some(usage) = ex["lead_usage_this_run"].as_object() {
            let input = usage.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
            let output = usage.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
            lines.push(format!(": Lead usage\t{input} in · {output} out"));
        }
        let attempts = ex["worker_attempts"].as_u64().unwrap_or(0);
        let retries = ex["retry_count"].as_u64().unwrap_or(0);
        let handoffs = ex["handoff_count"].as_u64().unwrap_or(0);
        lines.push(format!(
            ": Counters\t{attempts} attempts · {retries} retries · {handoffs} handoffs"
        ));
        if let Some(takeovers) = ex["lead_takeovers"].as_array() {
            for event in takeovers {
                if let Some(text) = event.as_str() {
                    lines.push(format!("! Lead takeover: {}", one_line(text)));
                }
            }
        }
        if let Some(fallbacks) = ex["fallback_events"].as_array() {
            for event in fallbacks {
                if let Some(text) = event.as_str() {
                    lines.push(format!("! Fallback: {}", one_line(text)));
                }
            }
        }
    }

    if !tasks.is_empty() {
        lines.push(String::new());
        for task in tasks {
            let id = task["id"].as_str().unwrap_or("worker");
            let state = task["state"].as_str().unwrap_or("unknown");
            let role = task["role"].as_str().unwrap_or("worker");
            let route = task["route"].as_str().unwrap_or("unknown");
            let live_detail = app
                .work_mode_members
                .iter()
                .find(|m| m.friendly_name.as_deref() == Some(id))
                .and_then(|m| m.detail.as_deref());
            let model = short_route_label(route);
            let mut summary = format!("{state} · {model} · {role}");
            if let Some(detail) = live_detail {
                summary.push_str(&format!(" · {}", one_line(detail)));
            } else if let Some(attempt) = task["last_attempt_route"].as_str()
                && attempt != route
            {
                summary.push_str(&format!(" (last {})", short_route_label(attempt)));
            }
            if let Some(usage) = task["provider_reported_usage_last_attempt"].as_object() {
                let input = usage.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
                let output = usage.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
                if input > 0 || output > 0 {
                    summary.push_str(&format!(" · {input} in / {output} out"));
                }
            }
            match state {
                "failed" | "handed_to_lead" | "blocked" => {
                    let note = task["note"].as_str().map(one_line).unwrap_or_default();
                    if note.is_empty() {
                        lines.push(format!("! Worker {}: {summary}", one_line(id)));
                    } else {
                        lines.push(format!("! Worker {}: {summary} — {note}", one_line(id)));
                    }
                }
                "running" | "completed" | "approved" | "awaiting_review" => {
                    lines.push(format!("+ Worker {}\t{summary}", one_line(id)));
                }
                _ => {
                    lines.push(format!(": Worker {}\t{summary}", one_line(id)));
                }
            }
        }
    } else if !app.work_mode_members.is_empty() {
        lines.push(String::new());
        for member in &app.work_mode_members {
            let name = member
                .friendly_name
                .as_deref()
                .unwrap_or(&member.session_id);
            let model = member.runtime.model.as_deref().unwrap_or("auto");
            let detail = member.detail.as_deref().unwrap_or(&member.status);
            lines.push(format!(
                "+ Worker {}\t{} · {model} · {}",
                one_line(name),
                one_line(&member.status),
                one_line(detail)
            ));
        }
    } else if execution.is_some() {
        lines.push(String::new());
        lines.push("- No Workers assigned in this run.".to_string());
    }

    if !gates.is_empty() {
        lines.push(String::new());
        for gate in gates {
            let id = gate["id"].as_str().unwrap_or("gate");
            let status = gate["status"].as_str().unwrap_or("unverified");
            let command = gate["command"].as_str().unwrap_or_default();
            let detail = format_gate_status(
                status,
                gate["exit_code"].as_i64(),
                gate["background"].as_str(),
            );
            match status {
                "passed" => lines.push(format!(
                    "+ Gate {}\t{detail} · {}",
                    one_line(id),
                    one_line(command)
                )),
                "failed" | "missing_exit_code" => lines.push(format!(
                    "! Gate {}: {detail} — {}",
                    one_line(id),
                    one_line(command)
                )),
                _ => lines.push(format!(
                    ": Gate {}\t{detail} · {}",
                    one_line(id),
                    one_line(command)
                )),
            }
        }
    }

    if let Some(ex) = execution {
        let quotas = ex["shared_quotas"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let models = ex["model_availability"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if !quotas.is_empty() || !models.is_empty() {
            lines.push(String::new());
            for sq in quotas {
                let group = sq["group"].as_str().unwrap_or_default();
                let st = sq["status"].as_str().unwrap_or("unknown");
                if sq["exhausted"].as_bool() == Some(true) {
                    lines.push(format!("! Quota {}: {}", one_line(group), one_line(st)));
                } else {
                    lines.push(format!(": Quota {}\t{}", one_line(group), one_line(st)));
                }
            }
            for mh in models {
                let route = mh["route"].as_str().unwrap_or_default();
                let qst = mh["quota_status"].as_str().unwrap_or("unknown");
                let avail = mh["available"].as_bool().unwrap_or(true);
                if !avail {
                    lines.push(format!(
                        "! Model {}: unavailable ({})",
                        short_route_label(route),
                        one_line(qst)
                    ));
                } else {
                    lines.push(format!(
                        ": Model {}\tavailable ({})",
                        short_route_label(route),
                        one_line(qst)
                    ));
                }
            }
        }
    }

    if let Some(reason) = incomplete {
        lines.push(String::new());
        let label = if blocked {
            "Blocked (not verified)"
        } else {
            "Incomplete"
        };
        lines.push(format!("! {label}: {}", one_line(reason)));
    }

    Some(("Work Mode · Run".to_string(), lines.join("\n")))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkModeUsageTarget {
    pub provider: String,
    pub is_api_key: Option<bool>,
    pub model_keys: Vec<String>,
}

fn normalize_usage_key(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn push_model_keys(keys: &mut Vec<String>, provider: &str, model: &str) {
    let mut push_norm = |raw: &str| {
        let norm = normalize_usage_key(raw);
        if !norm.is_empty() && !keys.contains(&norm) {
            keys.push(norm);
        }
    };
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return;
    }
    let without_upstream = trimmed.split('@').next().unwrap_or(trimmed).trim();
    push_norm(without_upstream);
    if let Some((_, tail)) = without_upstream.rsplit_once('/') {
        push_norm(tail);
    }
    if normalize_usage_key(provider) == "antigravity"
        && let Some(catalog) = crate::provider::antigravity::load_persisted_catalog()
    {
        let target_norm = normalize_usage_key(without_upstream);
        for entry in catalog.models {
            if entry.id.eq_ignore_ascii_case(without_upstream)
                || normalize_usage_key(&entry.id) == target_norm
            {
                if let Some(display_name) = entry.display_name.as_deref() {
                    push_norm(display_name);
                }
            }
        }
    }
}

fn merge_usage_target(
    targets: &mut Vec<WorkModeUsageTarget>,
    provider: &str,
    is_api_key: Option<bool>,
    model: &str,
) {
    let provider_trimmed = provider.trim();
    if provider_trimmed.is_empty() {
        return;
    }
    let provider_norm = normalize_usage_key(provider_trimmed);
    if provider_norm.is_empty() {
        return;
    }
    let mut keys = Vec::new();
    push_model_keys(&mut keys, provider_trimmed, model);
    if let Some(existing) = targets.iter_mut().find(|existing| {
        normalize_usage_key(&existing.provider) == provider_norm
            && existing.is_api_key == is_api_key
    }) {
        for key in keys {
            if !existing.model_keys.contains(&key) {
                existing.model_keys.push(key);
            }
        }
    } else {
        targets.push(WorkModeUsageTarget {
            provider: provider_trimmed.to_string(),
            is_api_key,
            model_keys: keys,
        });
    }
}

fn parse_route_usage_target(
    targets: &mut Vec<WorkModeUsageTarget>,
    route: &str,
) {
    let trimmed = route.trim();
    if trimmed.is_empty() || trimmed == "unknown" {
        return;
    }
    let (api_method, routed_model) = trimmed
        .split_once("::")
        .map_or(("", trimmed), |(method, rest)| (method, rest));
    let (provider_part, model_part) = routed_model
        .split_once(':')
        .map_or(("", routed_model), |(p, m)| (p, m));
    let provider = if !provider_part.trim().is_empty() {
        provider_part.trim()
    } else if !api_method.trim().is_empty() {
        api_method.trim()
    } else {
        return;
    };
    let method_lower = api_method.to_ascii_lowercase();
    let prov_lower = provider.to_ascii_lowercase();
    let is_api_key = if method_lower.contains("api-key") || method_lower.contains("api_key") {
        Some(true)
    } else if method_lower.contains("oauth") {
        Some(false)
    } else if matches!(
        prov_lower.as_str(),
        "zai" | "deepseek" | "moonshotai" | "kimi"
    ) {
        Some(true)
    } else {
        None
    };
    merge_usage_target(targets, provider, is_api_key, model_part);
}

fn collect_work_mode_usage_targets(
    app: &App,
    execution: Option<&serde_json::Value>,
) -> Vec<WorkModeUsageTarget> {
    let mut targets = Vec::new();
    if let Some(tasks) = execution.and_then(|ex| ex["tasks"].as_array()) {
        for task in tasks {
            let state = task["state"].as_str().unwrap_or("");
            let attempts = task["attempts"].as_u64().unwrap_or(0);
            let last_attempt = task["last_attempt_route"].as_str().filter(|s| !s.is_empty());
            if state == "cancelled" && attempts == 0 && last_attempt.is_none() {
                continue;
            }
            if let Some(route) = task["route"].as_str() {
                parse_route_usage_target(&mut targets, route);
            }
            if let Some(attempt) = last_attempt {
                parse_route_usage_target(&mut targets, attempt);
            }
        }
    }
    for member in &app.work_mode_members {
        let Some(model) = member.runtime.model.as_deref() else {
            continue;
        };
        let Some(provider) = member.runtime.provider.as_deref() else {
            continue;
        };
        let is_api_key = match member.runtime.auth_method.as_deref() {
            Some(method) if method.eq_ignore_ascii_case("API key") => Some(true),
            Some(method) if method.eq_ignore_ascii_case("OAuth") => Some(false),
            _ => None,
        };
        merge_usage_target(&mut targets, provider, is_api_key, model);
    }
    targets
}

fn target_matches_provider(target: &WorkModeUsageTarget, provider_name: &str) -> bool {
    if !super::model_context::usage_provider_matches(provider_name, &target.provider) {
        return false;
    }
    let name_lower = provider_name.to_ascii_lowercase();
    match target.is_api_key {
        Some(true) => name_lower.contains("api key"),
        Some(false) => !name_lower.contains("api key"),
        None => true,
    }
}

pub(super) fn filter_usage_reports_for_targets(
    reports: &[crate::usage::ProviderUsage],
    targets: &[WorkModeUsageTarget],
) -> Vec<crate::usage::ProviderUsage> {
    reports
        .iter()
        .filter_map(|report| {
            let matching: Vec<&WorkModeUsageTarget> = targets
                .iter()
                .filter(|target| target_matches_provider(target, &report.provider_name))
                .collect();
            if matching.is_empty() {
                return None;
            }
            let mut filtered = report.clone();
            let model_keys: Vec<&str> = matching
                .iter()
                .flat_map(|target| target.model_keys.iter().map(String::as_str))
                .collect();
            let has_model_specific_limits = filtered
                .provider_name
                .eq_ignore_ascii_case("Antigravity")
                || filtered.limits.iter().any(|limit| {
                    let norm_limit = normalize_usage_key(&limit.name);
                    model_keys.iter().any(|key| *key == norm_limit)
                });
            if has_model_specific_limits && !model_keys.is_empty() {
                filtered.limits.retain(|limit| {
                    let norm_limit = normalize_usage_key(&limit.name);
                    model_keys.iter().any(|key| *key == norm_limit)
                });
            }
            Some(filtered)
        })
        .collect()
}

pub(super) fn push_work_mode_status_cards(
    app: &mut App,
    settings: &crate::config::WorkModeConfig,
    execution: Option<&serde_json::Value>,
    active: bool,
) {
    app.inline_interactive_state = None;
    app.inline_view_state = None;
    app.usage_overlay = None;
    app.set_status_notice("Work Mode → status");

    let current_lead = current_session_lead_label(app);
    let run_card = format_work_mode_run_card(app, execution, active);
    let auto_selected = execution
        .and_then(|ex| ex.get("auto"))
        .and_then(|a| a["selected_mode"].as_str())
        .or(app.work_mode_selected_mode.as_deref());
    let auto_reason = execution
        .and_then(|ex| ex.get("auto"))
        .and_then(|a| a["selection_reason"].as_str())
        .or(app.work_mode_selection_reason.as_deref());
    let mut cards = vec![format_work_mode_settings_card(
        settings,
        current_lead.as_deref(),
        auto_selected,
        auto_reason,
        run_card.is_some(),
    )];
    if let Some(run_card) = run_card {
        cards.push(run_card);
    }

    let is_work_mode_card = |msg: &DisplayMessage| {
        msg.role == "usage"
            && msg
                .title
                .as_deref()
                .is_some_and(|title| title == "Work Mode" || title.starts_with("Work Mode · "))
    };
    let is_usage_report_card = |msg: &DisplayMessage| {
        msg.role == "usage"
            && !is_work_mode_card(msg)
            && (msg.content.starts_with('*')
                || msg
                    .title
                    .as_deref()
                    .is_some_and(|title| title == "Usage" || title.starts_with("Usage · ")))
    };
    let trailing_start = app
        .display_messages
        .iter()
        .rposition(|msg| !is_work_mode_card(msg) && !is_usage_report_card(msg))
        .map_or(0, |idx| idx + 1);
    if trailing_start < app.display_messages.len() {
        let replacement = cards.into_iter().map(|(title, content)| {
            let mut message = DisplayMessage::usage(content);
            message.title = Some(title);
            message
        });
        app.display_messages.splice(trailing_start.., replacement);
        app.bump_display_messages_version();
    } else {
        for (title, content) in cards {
            let mut message = DisplayMessage::usage(content);
            message.title = Some(title);
            app.push_display_message(message);
        }
    }

    let targets = collect_work_mode_usage_targets(app, execution);
    if !crate::tui::is_ssh_remote() && !targets.is_empty() {
        app.usage_provider_filter = None;
        app.work_mode_usage_targets = Some(targets);
        app.push_usage_loading_card();
        app.request_usage_report();
    } else {
        app.work_mode_usage_targets = None;
    }
}

pub(super) fn execute_args(app: &mut App, args: &[String]) {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if matches!(args.as_slice(), [] | ["status"] | ["show"]) {
        let cfg = crate::config::config().agents.work_mode.clone();
        push_work_mode_status_cards(app, &cfg, None, !app.work_mode_members.is_empty());
        return;
    }
    // Most commands don't need catalog data. A connected remote session
    // handles this on the daemon using its own catalog and credentials.
    let selectors = if matches!(
        args.as_slice(),
        ["routes", ..]
            | [
                "set",
                "lead" | "worker-pool" | "worker_pool" | "worker-substitutes"
                    | "worker_substitutes" | "fallback-leads" | "fallback_leads",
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
            if matches!(args.as_slice(), ["auto" | "single" | "multi" | "team"]) {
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

    #[test]
    fn work_mode_status_populates_live_worker_models_and_clears_on_archive() {
        use crate::tui::TuiState;

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut app = super::super::tests::create_test_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.swarm_enabled = false;

        let members = vec![
            crate::protocol::SwarmMemberStatus {
                session_id: "work:test:task-a".into(),
                friendly_name: Some("task-a".into()),
                status: "running".into(),
                detail: Some("step 2/8 · read_file src/lib.rs".into()),
                task_label: Some("Implement module A".into()),
                role: Some("implementation".into()),
                is_headless: Some(true),
                live_attachments: None,
                status_age_secs: Some(0),
                output_tail: None,
                report_back_to_session_id: Some(app.session.id.clone()),
                todo_progress: None,
                todo_items: Vec::new(),
                runtime: crate::protocol::SwarmMemberRuntime {
                    model: Some("gpt-5.4".into()),
                    provider: Some("OpenAI".into()),
                    auth_method: Some("OAuth".into()),
                    elapsed_secs: Some(3),
                    ..Default::default()
                },
            },
            crate::protocol::SwarmMemberStatus {
                session_id: "work:test:task-b".into(),
                friendly_name: Some("task-b".into()),
                status: "running".into(),
                detail: Some("step 1/8 · drafting proposal".into()),
                task_label: Some("Implement module B".into()),
                role: Some("implementation".into()),
                is_headless: Some(true),
                live_attachments: None,
                status_age_secs: Some(0),
                output_tail: None,
                report_back_to_session_id: Some(app.session.id.clone()),
                todo_progress: None,
                todo_items: Vec::new(),
                runtime: crate::protocol::SwarmMemberRuntime {
                    model: Some("gemini-2.5-pro".into()),
                    provider: Some("Gemini".into()),
                    auth_method: Some("OAuth".into()),
                    elapsed_secs: Some(2),
                    ..Default::default()
                },
            },
        ];

        assert!(app.handle_server_event(
            crate::protocol::ServerEvent::WorkModeStatus {
                lead_route: "claude-oauth::claude:claude-opus-4-6".into(),
                activity: "coding".into(),
                members,
                selected_mode: None,
                selection_reason: None,
            },
            &mut remote,
        ));

        assert!(app.inline_swarm_gallery_active());
        assert_eq!(app.active_swarm_agent_count(), 2);
        let summary = TuiState::subagent_status(&app).expect("work_mode summary");
        assert!(summary.contains("2 workers:"), "{summary}");
        assert!(summary.contains("task-a (gpt-5.4: step 2/8 · read_file src/lib.rs)"), "{summary}");
        assert!(summary.contains("task-b (gemini-2.5-pro: step 1/8 · drafting proposal)"), "{summary}");

        let data = app.info_widget_data();
        let swarm_info = data.swarm_info.as_ref().expect("swarm dock data populated");
        assert_eq!(swarm_info.managed_members.len(), 2);
        let rendered = crate::tui::info_widget::render_swarm_widget_for_test(&data, 60, 4);
        let text = rendered.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("gpt-5.4"), "{text}");
        assert!(text.contains("gemini-2.5-pro"), "{text}");

        assert!(app.handle_server_event(
            crate::protocol::ServerEvent::RuntimeCommandResult {
                id: 42,
                command: "work_mode".into(),
                data: serde_json::json!({"archived": true}),
                message: "Archived".into(),
            },
            &mut remote,
        ));
        assert!(!app.inline_swarm_gallery_active());
        assert_eq!(app.active_swarm_agent_count(), 0);
        assert!(TuiState::subagent_status(&app).is_none());
    }

    #[test]
    fn mode_status_renders_usage_style_cards_for_settings_and_active_run() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut app = super::super::tests::create_test_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        // 1. Local `/mode status` without active/recorded workers emits only the
        //    `Work Mode` settings card (no unfiltered provider/model limit dump).
        let before = app.display_messages.len();
        assert!(super::super::commands_dispatch::dispatch_local_command(
            &mut app,
            "/mode status"
        ));
        assert_eq!(app.display_messages.len(), before + 1);
        let msg = &app.display_messages[before];
        assert_eq!(msg.role, "usage");
        assert_eq!(msg.title.as_deref(), Some("Work Mode"));
        assert!(!app.usage_report_refreshing);
        let lines = crate::tui::ui::render_usage_message(
            msg,
            80,
            crate::config::DiffDisplayMode::Off,
        );
        let rendered = lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
        assert!(rendered.contains("Work Mode"), "{rendered}");
        assert!(rendered.contains("╭"), "{rendered}");
        assert!(rendered.contains("Mode"), "{rendered}");

        // 2. Remote `RuntimeCommandResult` with a worker using `gemini-4-hydrogen-high`
        //    on Antigravity renders `Work Mode`, `Work Mode · Run`, and `Usage · Workers`.
        let settings = crate::config::WorkModeConfig {
            mode: crate::config::WorkMode::Multi,
            ..Default::default()
        };
        assert!(app.handle_server_event(
            crate::protocol::ServerEvent::RuntimeCommandResult {
                id: 77,
                command: "work_mode".into(),
                data: serde_json::json!({
                    "settings": settings,
                    "is_status": true,
                    "active": true,
                    "execution": {
                        "lead": "claude-oauth::claude:claude-opus-4-6",
                        "activity": "coding",
                        "lead_usage_this_run": {"input": 1200, "output": 350},
                        "worker_attempts": 2,
                        "retry_count": 0,
                        "handoff_count": 0,
                        "lead_takeovers": [],
                        "shared_quotas": [],
                        "model_availability": [],
                        "tasks": [
                            {
                                "id": "task-a",
                                "state": "running",
                                "role": "implementation",
                                "route": "https::antigravity:gemini-4-hydrogen-high"
                            }
                        ],
                        "quality_gates": [
                            {
                                "id": "tests",
                                "status": "passed",
                                "exit_code": 0,
                                "command": "cargo test"
                            }
                        ],
                        "finished": false,
                        "blocked": false
                    }
                }),
                message: "plain fallback".into(),
            },
            &mut remote,
        ));
        assert_eq!(app.display_messages.len(), before + 3);
        assert_eq!(app.display_messages[before].title.as_deref(), Some("Work Mode"));
        assert_eq!(
            app.display_messages[before + 1].title.as_deref(),
            Some("Work Mode · Run")
        );
        assert_eq!(
            app.display_messages[before + 2].title.as_deref(),
            Some("Usage · Workers")
        );

        let run_lines = crate::tui::ui::render_usage_message(
            &app.display_messages[before + 1],
            80,
            crate::config::DiffDisplayMode::Off,
        );
        let run_rendered = run_lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
        assert!(run_rendered.contains("active · coding"), "{run_rendered}");
        assert!(run_rendered.contains("claude-opus-4-6 (claude-oauth)"), "{run_rendered}");
        assert!(run_rendered.contains("gemini-4-hydrogen-high (https)"), "{run_rendered}");
        assert!(run_rendered.contains("passed · cargo test"), "{run_rendered}");

        // 3. Delivering live provider usage filters to ONLY the provider and model
        //    actually used by the worker (`Gemini 4 Hydrogen (High)` on Antigravity),
        //    hiding unused models (`Claude Opus 4.6 (Thinking)`) and unused providers (`Z.AI`),
        //    and centers all cards horizontally in `centered = true` mode.
        app.handle_usage_report(vec![
            crate::usage::ProviderUsage {
                provider_name: "Antigravity".into(),
                limits: vec![
                    crate::usage::UsageLimit {
                        name: "Gemini 4 Hydrogen (High)".into(),
                        usage_percent: 58.0,
                        resets_at: None,
                    },
                    crate::usage::UsageLimit {
                        name: "Claude Opus 4.6 (Thinking)".into(),
                        usage_percent: 51.0,
                        resets_at: None,
                    },
                ],
                extra_info: vec![
                    ("Account".into(), "0***m@gmail.com".into()),
                    ("Last used".into(), "21m ago".into()),
                ],
                ..Default::default()
            },
            crate::usage::ProviderUsage {
                provider_name: "Z.AI (API key)".into(),
                extra_info: vec![
                    ("Key status".into(), "valid".into()),
                    (
                        "Local spend (this machine)".into(),
                        "$0.00 today · $1.13 this month · $1.13 all-time".into(),
                    ),
                ],
                ..Default::default()
            },
        ]);
        assert_eq!(app.display_messages.len(), before + 3);
        assert_eq!(app.display_messages[before].title.as_deref(), Some("Work Mode"));
        assert_eq!(app.display_messages[before + 1].title.as_deref(), Some("Work Mode · Run"));
        assert_eq!(app.display_messages[before + 2].title.as_deref(), Some("Antigravity"));
        let ag_card = &app.display_messages[before + 2].content;
        assert!(ag_card.contains("Gemini 4 Hydrogen (High)"), "{ag_card}");
        assert!(!ag_card.contains("Claude Opus 4.6"), "{ag_card}");

        app.centered = true;
        let backend = ratatui::backend::TestBackend::new(120, 45);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &app))
            .unwrap();
        let buf = terminal.backend().buffer();
        let mut screen = String::new();
        for y in 0..buf.area.height {
            let mut row = String::new();
            for x in 0..buf.area.width {
                row.push_str(buf[(x, y)].symbol());
            }
            screen.push_str(row.trim_end());
            screen.push('\n');
        }
        let top_border = screen
            .lines()
            .find(|line| line.contains('╭') && line.contains("Work Mode"))
            .unwrap_or_else(|| panic!("expected Work Mode card in viewport:\n{screen}"));
        let left_spaces = top_border.chars().take_while(|ch| *ch == ' ').count();
        assert!(
            left_spaces >= 10,
            "expected Work Mode card to be centered like /usage, left_spaces={left_spaces}:\n{screen}"
        );
        assert!(screen.contains("Antigravity"), "{screen}");
        assert!(screen.contains("42% left"), "{screen}");
        assert!(!screen.contains("Z.AI"), "{screen}");

        // 4. Running `/mode status` again with no workers replaces the trailing stack
        //    cleanly in place with just `Work Mode`.
        assert!(super::super::commands_dispatch::dispatch_local_command(
            &mut app,
            "/mode status"
        ));
        assert_eq!(app.display_messages.len(), before + 1);
        assert_eq!(app.display_messages[before].title.as_deref(), Some("Work Mode"));
    }

    #[test]
    fn auto_mode_status_renders_selection_estimate_transitions_and_picker_has_auto() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut app = super::super::tests::create_test_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();

        app.open_work_mode_picker();
        let picker = app
            .inline_interactive_state
            .as_ref()
            .expect("picker should open");
        assert!(picker.entries.iter().any(|e| e.name.contains("auto")));
        assert!(picker
            .entries
            .iter()
            .any(|e| e.name.contains("Dynamic switching")));
        app.inline_interactive_state = None;

        let settings = crate::config::WorkModeConfig {
            mode: crate::config::WorkMode::Auto,
            dynamic_switching: true,
            ..Default::default()
        };
        let execution = serde_json::json!({
            "lead": "claude-oauth::claude:claude-opus-4-6",
            "activity": "verifying",
            "finished": true,
            "blocked": false,
            "worker_attempts": 1,
            "retry_count": 0,
            "handoff_count": 1,
            "fallback_events": ["Auto mode switch (quota_exhaustion): multi -> single"],
            "auto": {
                "selected_mode": "single",
                "recommended_workers": 0,
                "selection_reason": "Single: remaining work is small",
                "estimation_basis": "heuristic",
                "estimated_cost_micros": null,
                "estimated_time_ms": 2400,
                "known_quota_summary": "unknown (conservatively bounded)",
                "transitions": [
                    {
                        "from": "single",
                        "to": "multi",
                        "checkpoint": "decomposition_completed",
                        "preserved_tasks": 0,
                        "preserved_gates": 1
                    },
                    {
                        "from": "multi",
                        "to": "single",
                        "checkpoint": "quota_exhaustion",
                        "preserved_tasks": 1,
                        "preserved_gates": 1
                    }
                ]
            },
            "tasks": [],
            "quality_gates": [
                {"id": "tests", "command": "cargo test", "status": "passed", "exit_code": 0}
            ]
        });

        let before = app.display_messages.len();
        assert!(app.handle_server_event(
            crate::protocol::ServerEvent::RuntimeCommandResult {
                id: 99,
                command: "work_mode".into(),
                data: serde_json::json!({
                    "is_status": true,
                    "active": false,
                    "settings": settings,
                    "execution": execution,
                }),
                message: "Auto status".into(),
            },
            &mut remote,
        ));
        assert_eq!(app.display_messages.len(), before + 2);
        let settings_card = &app.display_messages[before].content;
        assert!(settings_card.contains("auto (single)"), "{settings_card}");
        assert!(settings_card.contains("dynamic on"), "{settings_card}");
        let run_card = &app.display_messages[before + 1].content;
        assert!(run_card.contains("Auto mode\tsingle"), "{run_card}");
        assert!(
            run_card.contains("Estimate (heuristic)\tcost unknown · time ~2400ms"),
            "{run_card}"
        );
        assert!(
            run_card.contains("Transition\tsingle -> multi (decomposition_completed"),
            "{run_card}"
        );
        assert!(run_card.contains("! Fallback:"), "{run_card}");
    }
}
