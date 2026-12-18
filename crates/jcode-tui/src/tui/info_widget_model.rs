//! Runtime widget: the detail layer behind the status line's model segment.
//!
//! The overscroll status line owns the identity facts: reasoning effort,
//! auth method, directory, and branch. This widget carries the model
//! identity (provider + display name, raw id fallback) the line has no room
//! for, plus the runtime facts: the OpenAI service tier, the upstream route,
//! the transport, live throughput, and which session/swarm this is.

use super::InfoWidgetData;
use super::frame::{self, Framed};
use crate::tui::app::helpers::model_names::model_display_name;
use crate::tui::color_support::rgb;
use ratatui::prelude::*;

/// Content rows the Runtime widget renders, mirroring [`render_model_widget`].
#[cfg(test)]
pub(super) fn runtime_height(data: &InfoWidgetData) -> u16 {
    runtime_frame_rows(data).0.len() as u16
}

/// Runtime facts the Overview's Models section carries: the identity rows
/// only. Tier, live tok/s, and session identity moved to dedicated Overview
/// sections (tier row, session-spend row, session-identity row), so they are
/// filtered out here instead of rendering twice. Startup chrome placeholders
/// (empty icon, "Loading…") are dropped too: the pending reservation lives
/// in the tier and identity rows, not the models section.
const OVERVIEW_EXCLUDED_ROW_ICONS: [&str; 3] = ["⚡", "⏱", "◆"];

fn overview_model_rows(data: &InfoWidgetData) -> Vec<RuntimeRow> {
    runtime_rows(data)
        .into_iter()
        .filter(|row| !row.icon.is_empty() && !OVERVIEW_EXCLUDED_ROW_ICONS.contains(&row.icon))
        .collect()
}

/// Overview Models section: model rows only, no border. Repo TUI style
/// keeps UI chrome one row per visual row, so long routes truncate with an
/// ellipsis instead of wrapping into continuation rows that would push
/// later facts out of short panels.
pub(super) fn render_model_info_overview(data: &InfoWidgetData, inner: Rect) -> Vec<Line<'static>> {
    let max_len = inner.width.saturating_sub(2) as usize;
    overview_model_rows(data)
        .into_iter()
        .map(|row| row.into_line(max_len))
        .collect()
}

/// Overview rows used by the Models section, mirroring
/// [`render_model_info_overview`]. One display row per fact (truncated).
pub(crate) fn overview_models_height(data: &InfoWidgetData, _width: u16) -> u16 {
    overview_model_rows(data).len() as u16
}

pub(super) fn runtime_has_data(data: &InfoWidgetData) -> bool {
    !runtime_rows(data).is_empty()
}

/// Whether the runtime rows carry a fact beyond the queue-mode one.
/// Availability counting treats queue mode as its own section (it rides
/// the Models section visually but is a distinct fact), so the runtime
/// bucket must not light up for the queue row alone. The ◆ session-identity
/// row stays in this bucket: it is a runtime fact like the model rows.
pub(super) fn runtime_has_data_beyond_queue(data: &InfoWidgetData) -> bool {
    runtime_rows(data).iter().any(|row| row.icon != "⏳")
}

/// Keep a distinct runtime fact on the border without duplicating body facts.
pub(super) fn render_model_widget(data: &InfoWidgetData, inner: Rect) -> Framed {
    let max_len = inner.width as usize;
    let (rows, footer) = runtime_frame_rows(data);
    let lines = rows.into_iter().map(|row| row.into_line(max_len)).collect();
    Framed::body(lines)
        .title(frame::label("Runtime"))
        .footer_right(footer.into_line(max_len))
}

/// Overview section: every runtime fact as a row, no border. Long rows wrap
/// onto continuation lines instead of truncating, so no field is cut off.
/// Full runtime rows for tests: the Overview now renders the identity rows
/// through `render_model_info_overview`, so this full-facts renderer has no
/// production caller.
#[cfg(test)]
pub(super) fn render_model_info(data: &InfoWidgetData, inner: Rect) -> Vec<Line<'static>> {
    let max_len = inner.width.saturating_sub(2) as usize;
    runtime_rows(data)
        .into_iter()
        .flat_map(|row| row.into_wrapped_lines(max_len))
        .collect()
}

const TPS_ICON: &str = "⏱";

/// Only move a fact when another nonempty fact remains, never a startup spacer.
/// The overview still uses the complete, unchanged runtime row list.
fn runtime_frame_rows(data: &InfoWidgetData) -> (Vec<RuntimeRow>, RuntimeRow) {
    let mut rows = runtime_rows(data);
    if rows.iter().filter(|row| !row.text.is_empty()).count() > 1 {
        let index = [TPS_ICON, "↔", "⚡", "◆", "☁"]
            .iter()
            .find_map(|icon| rows.iter().position(|row| row.icon == *icon));
        if let Some(index) = index {
            let footer = rows.remove(index);
            return (rows, footer);
        }
    }
    let has_tps = rows.iter().any(|row| row.icon == TPS_ICON);
    let footer = RuntimeRow {
        icon: if has_tps { "↔" } else { TPS_ICON },
        icon_color: rgb(140, 180, 255),
        text: if has_tps {
            "transport n/a".into()
        } else if data.hide_tps {
            // Throughput hidden by `display.show_tps`: the placeholder is a
            // throughput row too, so it must not render.
            "".into()
        } else if data.startup_runtime_pending {
            "tok/s pending".into()
        } else {
            "tok/s n/a".into()
        },
        text_color: rgb(140, 140, 150),
        wrap: true,
        fallback_text: None,
    };
    (rows, footer)
}

struct RuntimeRow {
    icon: &'static str,
    icon_color: Color,
    text: String,
    text_color: Color,
    /// Narrower form used when `text` does not fit `max_len`. Identity rows
    /// carry a vendor prefix the status line already states, so dropping it
    /// keeps the model name itself visible instead of truncating it away.
    fallback_text: Option<String>,
    /// Chrome placeholders (startup "Loading…" slots) truncate instead of
    /// wrapping: they are transient filler, and repo TUI style keeps UI chrome
    /// on one row. Only the test-only full-facts renderer reads it; the
    /// production Overview never wraps placeholder chrome.
    #[cfg_attr(not(test), allow(dead_code))]
    wrap: bool,
}

impl Default for RuntimeRow {
    fn default() -> Self {
        Self {
            icon: "",
            icon_color: Color::Reset,
            text: String::new(),
            text_color: Color::Reset,
            fallback_text: None,
            wrap: true,
        }
    }
}

impl RuntimeRow {
    fn into_line(self, max_len: usize) -> Line<'static> {
        let Self {
            icon,
            icon_color,
            text,
            text_color,
            fallback_text,
            ..
        } = self;
        let build = |body: String| -> Line<'static> {
            if icon.is_empty() {
                Line::from(Span::styled(body, Style::default().fg(text_color)))
            } else {
                Line::from(vec![
                    Span::styled(format!("{icon} "), Style::default().fg(icon_color)),
                    Span::styled(body, Style::default().fg(text_color)),
                ])
            }
        };
        let line = build(text);
        if line.width() <= max_len {
            return line;
        }
        // The fuller form does not fit. Prefer the narrower one when it keeps
        // the fact readable instead of truncating it into an ellipsis.
        if let Some(fallback) = fallback_text {
            let narrower = build(fallback);
            if narrower.width() <= max_len {
                return narrower;
            }
        }
        jcode_tui_render::truncate_line_with_ellipsis_to_width(&line, max_len)
    }

    /// Same row, wrapped onto continuation lines instead of truncated. The
    /// icon rides the first line; continuation lines are indented under it so
    /// a wrapped row reads as one fact. A single source for render and height
    /// mirrors keeps them in lockstep. Only the test-only full-facts renderer
    /// (`render_model_info`) calls this; production renders single rows.
    #[cfg(test)]
    fn into_wrapped_lines(self, max_len: usize) -> Vec<Line<'static>> {
        let line = if self.icon.is_empty() {
            Line::from(Span::styled(
                self.text,
                Style::default().fg(self.text_color),
            ))
        } else {
            Line::from(vec![
                Span::styled(
                    format!("{} ", self.icon),
                    Style::default().fg(self.icon_color),
                ),
                Span::styled(self.text, Style::default().fg(self.text_color)),
            ])
        };
        if max_len == 0 {
            // Match the single-row path: a zero-width column still renders
            // one (empty) row, so render and height stay in lockstep.
            return vec![jcode_tui_render::truncate_line_with_ellipsis_to_width(
                &line, 0,
            )];
        }
        if !self.wrap {
            return vec![jcode_tui_render::truncate_line_with_ellipsis_to_width(
                &line, max_len,
            )];
        }
        crate::tui::markdown::wrap_line(line, max_len)
    }
}

fn runtime_rows(data: &InfoWidgetData) -> Vec<RuntimeRow> {
    let accent = rgb(140, 180, 255);
    let muted = rgb(140, 140, 150);
    let mut rows = Vec::new();

    // Selected (default) model + effort first: the primary identity of the
    // session. The home icon marks the default model the session runs on;
    // the status line shows a shortened form, the panel carries the provider
    // plus the model's configured name, curated family name, or picker
    // prettification. The raw wire id is never the panel's label.
    if let Some(model) = non_empty(data.model.as_deref()) {
        let pretty = model_display_name(model, non_empty(data.provider_name.as_deref()));
        let mut text = non_empty(data.provider_name.as_deref())
            .map(|provider| format!("{provider} · {pretty}"))
            .unwrap_or_else(|| pretty.clone());
        if let Some(effort) = non_empty(data.reasoning_effort.as_deref()) {
            text.push_str(&format!(" · {effort}"));
        }
        rows.push(RuntimeRow {
            icon: "🏠",
            icon_color: rgb(255, 135, 200),
            text,
            text_color: rgb(220, 220, 230),
            wrap: true,
            fallback_text: Some(pretty),
        });
    }

    // Agent model overrides from config. A concrete override always shows;
    // the explicit "inherit"/"coordinator" sentinels also render (as an
    // inherit row) so users can verify the setting in the panel, matching
    // the pickers' "inherit coordinator" entry. Like the memory row below,
    // the swarm row also appears for an effort-only setting
    // (`agents.swarm_effort` without `agents.swarm_model`), so users can
    // verify the worker effort in the panel.
    if let Some(model) = non_empty(data.swarm_model_override.as_deref()) {
        let inherited = is_inherit_sentinel(model);
        let mut text = if inherited {
            "inherit coordinator".to_string()
        } else {
            model_display_name(model, non_empty(data.provider_name.as_deref()))
        };
        if !inherited && let Some(effort) = non_empty(data.swarm_model_effort.as_deref()) {
            text.push_str(&format!(" · {effort}"));
        }
        rows.push(RuntimeRow {
            icon: "🐝",
            icon_color: rgb(255, 200, 100),
            text,
            text_color: muted,
            wrap: true,
            fallback_text: None,
        });
    } else if let Some(effort) = non_empty(data.swarm_model_effort.as_deref()) {
        rows.push(RuntimeRow {
            icon: "🐝",
            icon_color: rgb(255, 200, 100),
            text: format!("· {effort}"),
            text_color: muted,
            wrap: true,
            fallback_text: None,
        });
    }
    // The memory row also appears for an effort-only setting
    // (`agents.memory_effort` without a model override), so users can
    // verify the sidecar effort in the panel.
    if let Some(model) = non_empty(data.memory_model_override.as_deref()) {
        let inherited = is_inherit_sentinel(model);
        let mut text = if inherited {
            "inherit coordinator".to_string()
        } else {
            model_display_name(model, non_empty(data.provider_name.as_deref()))
        };
        if !inherited && let Some(effort) = non_empty(data.memory_model_effort.as_deref()) {
            text.push_str(&format!(" · {effort}"));
        }
        rows.push(RuntimeRow {
            icon: "🧠",
            icon_color: rgb(200, 150, 255),
            text,
            text_color: muted,
            wrap: true,
            fallback_text: None,
        });
    } else if let Some(effort) = non_empty(data.memory_model_effort.as_deref()) {
        rows.push(RuntimeRow {
            icon: "🧠",
            icon_color: rgb(200, 150, 255),
            text: format!("· {effort}"),
            text_color: muted,
            wrap: true,
            fallback_text: None,
        });
    }

    let is_openai = data
        .provider_name
        .as_deref()
        .is_some_and(|provider| provider.trim().to_ascii_lowercase().starts_with("openai"));
    if is_openai && let Some(tier) = data.service_tier.as_deref().and_then(short_service_tier) {
        rows.push(RuntimeRow {
            icon: "⚡",
            icon_color: rgb(200, 140, 255),
            text: if tier.contains(" ← ") || tier.ends_with(" ?") {
                tier.to_string()
            } else {
                format!("{tier} tier")
            },
            text_color: rgb(200, 140, 255),
            wrap: true,
            fallback_text: None,
        });
    }

    if let Some(upstream) = non_empty(data.upstream_provider.as_deref()) {
        rows.push(RuntimeRow {
            icon: "☁",
            icon_color: accent,
            text: format!("via {upstream}"),
            text_color: rgb(220, 190, 120),
            wrap: true,
            fallback_text: None,
        });
    }

    if let Some(connection) = non_empty(data.connection_type.as_deref()) {
        rows.push(RuntimeRow {
            icon: "↔",
            icon_color: accent,
            text: connection.to_lowercase(),
            text_color: muted,
            wrap: true,
            fallback_text: None,
        });
    }

    // Queue mode only changes behavior while it is on, so the row appears
    // for Some(true) and not for the default Some(false): the panel carries
    // active state, and the Overview's Models section counts the row toward
    // availability only while it renders.
    if data.queue_mode == Some(true) {
        rows.push(RuntimeRow {
            icon: "⏳",
            icon_color: rgb(255, 193, 7),
            text: "queue mode on".to_string(),
            text_color: muted,
            wrap: true,
            fallback_text: None,
        });
    }

    if let Some(tps) = data.tokens_per_second
        && tps.is_finite()
        && tps > 0.1
    {
        rows.push(RuntimeRow {
            icon: TPS_ICON,
            icon_color: accent,
            text: format!("{tps:.0} tok/s"),
            text_color: muted,
            wrap: true,
            fallback_text: None,
        });
    }

    let mut session_parts = Vec::new();
    if let Some(name) = non_empty(data.session_name.as_deref()) {
        session_parts.push(name.to_string());
    }
    if let Some(sessions) = data.session_count.filter(|n| *n > 1) {
        session_parts.push(format!("{sessions} sessions"));
    }
    if !session_parts.is_empty() {
        rows.push(RuntimeRow {
            icon: "◆",
            icon_color: accent,
            text: session_parts.join(" · "),
            text_color: muted,
            wrap: true,
            fallback_text: None,
        });
    }

    // The overview reserves startup "Loading…" rows in its own tier and
    // identity sections, so runtime_rows needs no pending reservation: the
    // remote snapshot lands in place without pushing Changes down.

    rows
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// The "inherit"/"coordinator" sentinels mean the worker takes the
/// coordinator's model instead of a concrete override. Case-insensitive like
/// the server's `is_inherit_sentinel` so a hand-edited config still matches.
fn is_inherit_sentinel(model: &str) -> bool {
    let trimmed = model.trim();
    trimmed.eq_ignore_ascii_case("inherit") || trimmed.eq_ignore_ascii_case("coordinator")
}

fn short_service_tier(service_tier: &str) -> Option<&str> {
    let service_tier = service_tier.trim();
    if service_tier.is_empty() || service_tier == "off" || service_tier == "default" {
        return None;
    }
    Some(match service_tier {
        "priority" => "fast",
        "ultrafast" => "ultrafast",
        "flex" => "flex",
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::info_widget::{AuthMethod, InfoWidgetData};

    fn data() -> InfoWidgetData {
        InfoWidgetData {
            model: Some("gpt-5-codex".to_string()),
            reasoning_effort: Some("high".to_string()),
            service_tier: Some("priority".to_string()),
            provider_name: Some("openai".to_string()),
            auth_method: AuthMethod::OpenAIOAuth,
            working_dir: Some("/home/me/jcode".to_string()),
            ..Default::default()
        }
    }

    fn text(lines: Vec<Line<'static>>) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn runtime_widget_shows_model_and_effort_plus_runtime_detail() {
        let mut d = data();
        d.connection_type = Some("websocket".to_string());
        d.tokens_per_second = Some(61.7);
        let out = text(render_model_widget(&d, Rect::new(0, 0, 30, 8)).all_lines());
        // The panel leads with the provider + pretty model name + effort
        // (user-requested), then the runtime detail. Identity facts that only
        // the status line owns (auth, dir) stay out.
        for owned in ["OAuth", "jcode"] {
            assert!(
                !out.contains(owned),
                "{owned:?} belongs to the status line: {out}"
            );
        }
        assert!(out.contains("openai · GPT-5 Codex · high"), "{out}");
        assert!(
            !out.contains("gpt-5-codex"),
            "raw id must be prettified: {out}"
        );
        assert!(out.contains("fast tier"), "{out}");
        assert!(out.contains("websocket"), "{out}");
        assert!(out.contains("62 tok/s"), "{out}");
    }

    #[test]
    fn identity_row_prettifies_routing_ids_instead_of_showing_them_raw() {
        // Gateway deployment ids carry routing paths. The panel is an indicator,
        // not a copy-paste surface, so it shows a readable name.
        let mut d = data();
        d.model = Some(
            "fireworks_revolut-non-coding/accounts/revolut-non-coding/deployments/flash-2"
                .to_string(),
        );
        let out = text(render_model_widget(&d, Rect::new(0, 0, 60, 8)).all_lines());
        assert!(out.contains("Flash 2"), "{out}");
        assert!(!out.contains("deployments"), "{out}");
        assert!(!out.contains("fireworks_revolut"), "{out}");
    }

    #[test]
    fn identity_row_uses_configured_model_name_from_the_provider_profile() {
        // A `[providers.<profile>.models] name` is the operator's chosen label.
        // Remote clients do not inherit the daemon's profile env marker, so the
        // provider label reported by the session must resolve it too.
        let _env = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().expect("tempdir");
        let prev_home = jcode_env::var_os("JCODE_HOME");
        let prev_marker = jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE");
        crate::env::set_var("JCODE_HOME", temp.path());
        crate::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
        let config_path = crate::config::Config::path().expect("config path");
        std::fs::create_dir_all(config_path.parent().expect("config parent"))
            .expect("create config dir");
        std::fs::write(
            &config_path,
            r#"
[providers.label-gateway]
base_url = "https://gateway.example.test/v1"

[[providers.label-gateway.models]]
id = "fireworks/accounts/deployments/flash-2"
name = "flash-2"
"#,
        )
        .expect("write config");
        crate::config::Config::invalidate_cache();

        let mut d = data();
        d.model = Some("fireworks/accounts/deployments/flash-2".to_string());
        d.provider_name = Some("label-gateway".to_string());
        let out = text(render_model_widget(&d, Rect::new(0, 0, 60, 8)).all_lines());
        assert!(out.contains("label-gateway · flash-2"), "{out}");

        for (key, value) in [
            ("JCODE_HOME", prev_home),
            ("JCODE_NAMED_PROVIDER_PROFILE", prev_marker),
        ] {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        crate::config::Config::invalidate_cache();
    }

    #[test]
    fn identity_row_without_provider_has_no_leading_separator() {
        let mut d = data();
        d.provider_name = None;
        d.service_tier = None;
        let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        assert!(out.contains("🏠 GPT-5 Codex · high"), "{out}");
        assert!(!out.contains("· GPT-5 Codex"), "{out}");
        for provider in ["", "   "] {
            let mut d = data();
            d.provider_name = Some(provider.to_string());
            let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
            assert!(!out.contains("🏠 · "), "provider {provider:?}: {out}");
        }
    }

    #[test]
    fn identity_row_drops_provider_prefix_before_truncating_the_model_name() {
        // A narrow Overview must not eat the model name to keep the vendor
        // prefix: the status line already states the provider.
        let mut d = data();
        d.service_tier = None;
        let wide = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        assert!(wide.contains("openai · GPT-5 Codex"), "{wide}");

        let narrow = text(render_model_widget(&d, Rect::new(0, 0, 20, 8)).all_lines());
        assert!(!narrow.contains("openai"), "prefix should go: {narrow}");
        assert!(
            narrow.contains("GPT-5 Codex"),
            "model must survive: {narrow}"
        );
    }

    #[test]
    fn identity_row_effort_suffix_still_appends() {
        let mut d = data();
        d.reasoning_effort = Some("medium".to_string());
        let (rows, _) = runtime_frame_rows(&d);
        let identity = rows
            .iter()
            .find(|row| row.icon == "🏠")
            .expect("identity row renders");
        assert_eq!(identity.text, "openai · GPT-5 Codex · medium");
        let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        assert!(out.contains("openai · GPT-5 Codex · medium"), "{out}");
    }

    #[test]
    fn compact_tier_reports_keep_reported_tier_visible() {
        let mut d = data();
        for status in ["default ← Ultrafast", "Ultrafast ?"] {
            d.service_tier = Some(status.into());
            let out = text(render_model_info(&d, Rect::new(0, 0, 34, 8)));
            assert!(out.contains(status), "{out}");
            assert!(!out.contains(" tier"), "{out}");
            let framed = text(render_model_widget(&d, Rect::new(0, 0, 38, 8)).all_lines());
            assert!(framed.contains(status), "{framed}");
            for width in [18, 24, 34] {
                let lines = render_model_info(&d, Rect::new(0, 0, width, 8));
                for line in &lines {
                    assert!(line.width() <= width as usize, "{line:?}");
                }
                if status.starts_with("default") {
                    assert!(text(lines).contains("default"));
                }
            }
        }
    }

    #[test]
    fn service_tier_only_for_openai() {
        let mut d = data();
        d.provider_name = Some("deepseek".to_string());
        assert!(
            !text(render_model_widget(&d, Rect::new(0, 0, 30, 8)).all_lines()).contains("tier")
        );
        for tier in [None, Some("off"), Some("default")] {
            let mut d = data();
            d.service_tier = tier.map(str::to_string);
            // The selected model row always renders, so the widget has data;
            // the tier row must not.
            assert!(runtime_has_data(&d), "tier {tier:?}");
            let out = text(render_model_widget(&d, Rect::new(0, 0, 30, 8)).all_lines());
            assert!(!out.contains("tier"), "tier {tier:?}: {out}");
        }
    }

    #[test]
    fn identity_only_session_renders_just_the_model_row() {
        let mut d = data();
        d.service_tier = None;
        // With no runtime detail, the selected model + effort row still
        // renders: the panel always shows what model the session runs on.
        assert_eq!(runtime_height(&d), 1);
    }

    #[test]
    fn footer_moves_facts_once_and_preserves_overview() {
        for (connection, tps, session, expected) in [
            (Some("websocket"), None, None, "websocket"),
            (None, None, Some("sauropod"), "fast tier"),
            (Some("websocket"), Some(61.7), Some("sauropod"), "62 tok/s"),
        ] {
            let mut d = data();
            d.connection_type = connection.map(str::to_string);
            d.tokens_per_second = tps;
            d.session_name = session.map(str::to_string);
            let overview = text(render_model_info(&d, Rect::new(0, 0, 80, 8)));
            let (rows, footer) = runtime_frame_rows(&d);
            assert_eq!(footer.text, expected);
            assert!(!rows.is_empty());
            assert!(rows.iter().all(|row| row.text != expected));
            let framed = render_model_widget(&d, Rect::new(0, 0, 80, 8));
            assert_eq!(framed.lines.len() as u16, runtime_height(&d));
            assert_eq!(text(framed.all_lines()).matches(expected).count(), 1);
            assert_eq!(overview.matches(expected).count(), 1);
        }
    }

    #[test]
    fn single_facts_keep_body_and_use_distinct_unavailable_metric() {
        for icon in ["⚡", "↔", "☁", "◆", TPS_ICON] {
            let mut d = data();
            d.model = None;
            d.reasoning_effort = None;
            d.service_tier = (icon == "⚡").then(|| "priority".into());
            d.connection_type = (icon == "↔").then(|| "websocket".into());
            d.upstream_provider = (icon == "☁").then(|| "fireworks".into());
            d.session_name = (icon == "◆").then(|| "sauropod".into());
            d.tokens_per_second = (icon == TPS_ICON).then_some(61.7);
            let (rows, footer) = runtime_frame_rows(&d);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].icon, icon);
            assert_ne!(footer.icon, icon);
            assert!(footer.text.ends_with("n/a"));
            assert_eq!(runtime_height(&d), 1);
        }
    }

    #[test]
    fn startup_slots_keep_height_and_report_pending_throughput() {
        for tier in [None, Some("priority")] {
            let mut d = data();
            d.model = None;
            d.reasoning_effort = None;
            d.service_tier = tier.map(str::to_string);
            d.startup_runtime_pending = true;
            let (rows, footer) = runtime_frame_rows(&d);
            // The pending placeholder lives in the Overview's tier and
            // identity sections now, so the runtime body only carries real
            // facts: the tier row when a tier is set, nothing otherwise.
            let expected = usize::from(tier.is_some());
            assert_eq!(rows.len(), expected);
            assert_eq!(runtime_height(&d), expected as u16);
            assert_eq!(footer.text, "tok/s pending");
            assert!(rows.iter().all(|row| row.text != footer.text));
        }
    }

    #[test]
    fn invalid_throughput_is_unavailable_not_a_live_metric() {
        for tps in [0.0, 0.1, -1.0, f32::NAN, f32::INFINITY] {
            let mut d = data();
            d.model = None;
            d.reasoning_effort = None;
            d.tokens_per_second = Some(tps);
            let (rows, footer) = runtime_frame_rows(&d);
            assert_eq!(rows.len(), 1);
            assert_eq!(footer.text, "tok/s n/a");
        }
    }

    #[test]
    fn overview_height_counts_identity_rows_only() {
        let mut d = data();
        d.connection_type = Some("websocket".into());
        d.tokens_per_second = Some(61.7);
        d.session_name = Some("sauropod".into());
        // Full-facts render (test-only) keeps every runtime row; the widget
        // moves the throughput row to its footer, so body and full render
        // differ.
        assert_eq!(
            render_model_info(&d, Rect::new(0, 0, 80, 8)).len() as u16,
            5
        );
        assert_eq!(runtime_height(&d), 4);
        // The Overview's Models section carries the identity rows only:
        // tier, live throughput, and session facts have their own Overview
        // sections now.
        let overview = render_model_info_overview(&d, Rect::new(0, 0, 80, 8));
        assert_eq!(overview.len() as u16, overview_models_height(&d, 80));
        assert_eq!(overview_models_height(&d, 80), 2);
        // Startup placeholders never leak into the Models section: the
        // "Loading…" reservation lives in the tier and identity rows.
        d.startup_runtime_pending = true;
        d.service_tier = None;
        d.connection_type = None;
        d.tokens_per_second = None;
        d.session_name = None;
        // No transient slot here: the overview's tier and identity sections
        // carry their own "Loading…" reservations while the snapshot is
        // pending, so the snapshot lands in place without pushing rows down.
        assert_eq!(
            render_model_info(&d, Rect::new(0, 0, 80, 8)).len() as u16,
            1
        );
        assert_eq!(overview_models_height(&d, 80), 1);
    }

    #[test]
    fn height_matches_rendered_rows() {
        let mut d = data();
        d.upstream_provider = Some("fireworks".to_string());
        d.session_name = Some("sauropod".to_string());
        d.session_count = Some(3);
        let framed = render_model_widget(&d, Rect::new(0, 0, 30, 8));
        assert_eq!(framed.lines.len() as u16, runtime_height(&d));
        assert!(text(framed.all_lines()).contains("via fireworks"));
    }

    #[test]
    fn swarm_and_memory_override_rows_render_when_set() {
        let mut d = data();
        d.service_tier = None;
        d.swarm_model_override = Some("glm-5.2".to_string());
        d.swarm_model_effort = Some("low".to_string());
        d.memory_model_override = Some("gemini-3.8-flash".to_string());
        d.memory_model_effort = Some("none".to_string());
        let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        // Known families get the pretty name; an id with no curated family
        // falls through to the picker prettifier, which title-cases it.
        assert!(out.contains("🐝 GLM-5.2 · low"), "{out}");
        assert!(out.contains("🧠 Gemini 3.8 Flash · none"), "{out}");
        assert!(
            !out.contains("gemini-3.8-flash"),
            "raw id must be prettified: {out}"
        );
        // Selected model row plus the two override rows.
        assert_eq!(runtime_height(&d), 3);
    }

    #[test]
    fn override_rows_prettify_known_families_without_provider_prefix() {
        // The provider prefix belongs to the session identity row only; the
        // override rows show the pretty model name alone.
        let mut d = data();
        d.service_tier = None;
        d.swarm_model_override = Some("claude-opus-4-8".to_string());
        d.memory_model_override = Some("gpt-5.1-codex-max".to_string());
        let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        assert!(out.contains("🐝 Claude Opus 4.8"), "{out}");
        assert!(
            !out.contains("🐝 openai · Claude Opus 4.8"),
            "no provider prefix on override rows: {out}"
        );
        assert!(out.contains("🧠 GPT-5.1 Codex Max"), "{out}");
    }

    #[test]
    fn memory_effort_only_still_renders_memory_row() {
        // `agents.memory_effort` without a model override must still show the
        // memory row, so an effort-only setting is verifiable in the panel.
        let mut d = data();
        d.service_tier = None;
        d.memory_model_effort = Some("low".to_string());
        let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        assert!(out.contains("🧠 · low"), "{out}");
        assert_eq!(runtime_height(&d), 2);
    }

    #[test]
    fn swarm_effort_only_still_renders_swarm_row() {
        // `agents.swarm_effort` without `agents.swarm_model` must still show
        // the swarm row, so an effort-only setting is verifiable in the panel
        // (mirrors the memory row's effort-only branch).
        let mut d = data();
        d.service_tier = None;
        d.swarm_model_effort = Some("low".to_string());
        let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        assert!(out.contains("🐝 · low"), "{out}");
        // The Overview section renders the same rows via render_model_info.
        let overview = text(render_model_info(&d, Rect::new(0, 0, 40, 8)));
        assert!(overview.contains("🐝 · low"), "{overview}");
        assert_eq!(runtime_height(&d), 2);
    }

    #[test]
    fn inherit_sentinels_render_explicit_inherit_rows() {
        // `agents.swarm_model = "inherit"` (or "coordinator") is an explicit
        // setting users must be able to verify in the panel, not a silent no-op:
        // the row renders "inherit coordinator" and drops the effort suffix
        // (inherited workers use the coordinator's settings wholesale).
        let mut d = data();
        d.service_tier = None;
        d.swarm_model_override = Some(" Inherit ".to_string());
        d.swarm_model_effort = Some("low".to_string());
        d.memory_model_override = Some("coordinator".to_string());
        let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        assert!(out.contains("🐝 inherit coordinator"), "{out}");
        assert!(out.contains("🧠 inherit coordinator"), "{out}");
        assert!(!out.contains("· low"), "{out}");
        // The Overview section renders the same rows via render_model_info.
        let overview = text(render_model_info(&d, Rect::new(0, 0, 40, 8)));
        assert!(overview.contains("🐝 inherit coordinator"), "{overview}");
        // Selected model row plus one inherit row per override target.
        assert_eq!(runtime_height(&d), 3);
    }

    #[test]
    fn inherit_overrides_render_no_row() {
        let mut d = data();
        d.service_tier = None;
        assert_eq!(runtime_height(&d), 1);
    }

    #[test]
    fn queue_mode_row_renders_when_on_and_hides_when_off() {
        // Queue mode only changes behavior while it is on, so the row must
        // appear for Some(true) and stay absent for Some(false)/None (the
        // panel carries active state, not the default).
        let mut d = data();
        d.queue_mode = Some(true);
        let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
        assert!(out.contains("⏳ queue mode on"), "{out}");
        // The Overview section renders the same rows via render_model_info.
        let overview = text(render_model_info(&d, Rect::new(0, 0, 40, 8)));
        assert!(overview.contains("⏳ queue mode on"), "{overview}");

        for mode in [Some(false), None] {
            let mut d = data();
            d.queue_mode = mode;
            let out = text(render_model_widget(&d, Rect::new(0, 0, 40, 8)).all_lines());
            assert!(!out.contains("queue mode"), "mode {mode:?}: {out}");
        }
    }
}
