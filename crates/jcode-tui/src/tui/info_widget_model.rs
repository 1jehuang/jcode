//! Selected session identity and runtime details.

use super::InfoWidgetData;
use super::frame::{self, Framed};
use crate::tui::color_support::rgb;
use ratatui::prelude::*;

/// Content rows the Runtime widget renders, mirroring [`render_model_widget`].
#[cfg(test)]
pub(super) fn runtime_height(data: &InfoWidgetData) -> u16 {
    (identity_rows(data).len() + runtime_frame_rows(data).0.len()) as u16
}

/// Content rows in the unframed overview, which retains every runtime fact.
pub(crate) fn overview_runtime_height(data: &InfoWidgetData) -> u16 {
    (identity_rows(data).len() + runtime_rows(data).len()) as u16
}

pub(super) fn runtime_has_data(data: &InfoWidgetData) -> bool {
    !identity_rows(data).is_empty() || !runtime_rows(data).is_empty()
}

/// Keep a distinct runtime fact on the border without duplicating body facts.
pub(super) fn render_model_widget(data: &InfoWidgetData, inner: Rect) -> Framed {
    let max_len = inner.width as usize;
    let (rows, footer) = runtime_frame_rows(data);
    let lines = identity_rows(data)
        .into_iter()
        .chain(rows)
        .map(|row| row.into_line(max_len))
        .collect();
    let framed = Framed::body(lines).title(frame::label("Runtime"));
    match footer {
        Some(footer) => framed.footer_right(footer.into_line(max_len)),
        None => framed,
    }
}

/// Overview section: every runtime fact as a row, no border.
pub(super) fn render_model_info(data: &InfoWidgetData, inner: Rect) -> Vec<Line<'static>> {
    let max_len = inner.width.saturating_sub(2) as usize;
    identity_rows(data)
        .into_iter()
        .chain(runtime_rows(data))
        .map(|row| row.into_line(max_len))
        .collect()
}

/// Only move a fact when another nonempty fact remains, never a startup spacer.
/// The overview still uses the complete, unchanged runtime row list.
fn runtime_frame_rows(data: &InfoWidgetData) -> (Vec<RuntimeRow>, Option<RuntimeRow>) {
    let mut rows = runtime_rows(data);
    if rows.iter().filter(|row| !row.text.is_empty()).count() > 1 {
        let index = ["⚡", "☁"]
            .iter()
            .find_map(|icon| rows.iter().position(|row| row.icon == *icon));
        if let Some(index) = index {
            let footer = rows.remove(index);
            return (rows, Some(footer));
        }
    }
    (rows, None)
}

struct RuntimeRow {
    icon: &'static str,
    icon_color: Color,
    text: String,
    text_color: Color,
}

impl RuntimeRow {
    fn into_line(self, max_len: usize) -> Line<'static> {
        let text = self
            .text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>();
        let line = if self.icon.is_empty() {
            Line::from(Span::styled(text, Style::default().fg(self.text_color)))
        } else {
            Line::from(vec![
                Span::styled(
                    format!("{} ", self.icon),
                    Style::default().fg(self.icon_color),
                ),
                Span::styled(text, Style::default().fg(self.text_color)),
            ])
        };
        jcode_tui_render::truncate_line_with_ellipsis_to_width(&line, max_len)
    }
}

fn identity_rows(data: &InfoWidgetData) -> Vec<RuntimeRow> {
    let accent = rgb(140, 180, 255);
    let muted = rgb(140, 140, 150);
    let mut rows = Vec::new();

    if let Some(model) = non_empty(data.model.as_deref()) {
        let mut text = crate::tui::session_facts::pretty_model(model);
        if let Some(effort) = non_empty(data.reasoning_effort.as_deref()) {
            text.push_str(&format!(" · {effort}"));
        }
        rows.push(RuntimeRow {
            icon: "◆",
            icon_color: accent,
            text,
            text_color: rgb(220, 220, 230),
        });
    }
    let mut identity = non_empty(data.provider_name.as_deref()).map_or_else(
        String::new,
        crate::tui::ui::input_ui::overscroll_provider_display,
    );
    if let Some((auth, _)) = crate::tui::ui::input_ui::overscroll_auth_label(data.auth_method) {
        if !identity.is_empty() {
            identity.push_str(" · ");
        }
        identity.push_str(auth);
    }
    if !identity.is_empty() {
        rows.push(RuntimeRow {
            icon: "",
            icon_color: accent,
            text: identity,
            text_color: muted,
        });
    }
    if matches!(
        data.auth_method,
        super::AuthMethod::AnthropicOAuth | super::AuthMethod::OpenAIOAuth
    ) && let Some(account) = non_empty(data.oauth_account_label.as_deref()).or_else(|| {
        data.usage_info
            .as_ref()
            .and_then(|usage| non_empty(usage.account_hint.as_deref()))
    }) {
        rows.push(RuntimeRow {
            icon: "",
            icon_color: accent,
            text: format!("Account {account}"),
            text_color: muted,
        });
    }

    rows
}

fn runtime_rows(data: &InfoWidgetData) -> Vec<RuntimeRow> {
    let accent = rgb(140, 180, 255);
    let muted = rgb(140, 140, 150);
    let mut rows = Vec::new();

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
        });
    }

    if let Some(upstream) = non_empty(data.upstream_provider.as_deref()) {
        rows.push(RuntimeRow {
            icon: "☁",
            icon_color: accent,
            text: format!("via {upstream}"),
            text_color: rgb(220, 190, 120),
        });
    }

    // The initial remote snapshot normally supplies the tier row.
    // Keep two transient slots so applying it does not push Changes down. Never
    // guess either value, and never retain slots after the owner clears pending.
    if data.startup_runtime_pending {
        while rows.len() < 2 {
            rows.push(RuntimeRow {
                icon: "",
                icon_color: muted,
                text: if rows.is_empty() {
                    "Loading…".into()
                } else {
                    String::new()
                },
                text_color: muted,
            });
        }
    }

    rows
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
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
    fn runtime_widget_keeps_selected_model_provider_and_auth_while_idle() {
        let mut d = data();
        d.connection_type = Some("websocket".to_string());
        d.tokens_per_second = Some(61.7);
        let out = text(render_model_widget(&d, Rect::new(0, 0, 30, 8)).all_lines());
        for fact in ["Codex", "high", "OpenAI", "OAuth"] {
            assert!(out.contains(fact), "missing {fact}: {out}");
        }
        assert!(out.contains("fast tier"), "{out}");
        assert!(!out.contains("websocket"), "{out}");
        assert!(!out.contains("tok/s"), "{out}");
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
            assert!(runtime_rows(&d).is_empty(), "tier {tier:?}");
        }
    }

    #[test]
    fn identity_only_session_keeps_runtime_widget() {
        let mut d = data();
        d.service_tier = None;
        assert!(runtime_has_data(&d));
        assert_eq!(runtime_height(&d), 2);
    }

    #[test]
    fn footer_moves_facts_once_and_preserves_overview() {
        for (upstream, tps, expected) in [
            (Some("fireworks"), None, "fast tier"),
            (Some("fireworks"), Some(61.7), "fast tier"),
        ] {
            let mut d = data();
            d.upstream_provider = upstream.map(str::to_string);
            d.tokens_per_second = tps;
            let overview = text(render_model_info(&d, Rect::new(0, 0, 80, 8)));
            let (rows, footer) = runtime_frame_rows(&d);
            let footer = footer.expect("multiple facts should populate footer");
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
    fn single_facts_keep_body_without_placeholder_footer() {
        for icon in ["⚡", "☁"] {
            let mut d = data();
            d.service_tier = (icon == "⚡").then(|| "priority".into());
            d.upstream_provider = (icon == "☁").then(|| "fireworks".into());
            let (rows, footer) = runtime_frame_rows(&d);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].icon, icon);
            assert!(footer.is_none());
            assert_eq!(runtime_height(&d), 3);
        }
    }

    #[test]
    fn startup_slots_keep_height_without_placeholder_footer() {
        for tier in [None, Some("priority")] {
            let mut d = data();
            d.service_tier = tier.map(str::to_string);
            d.startup_runtime_pending = true;
            let (rows, footer) = runtime_frame_rows(&d);
            assert_eq!(rows.len(), 2);
            assert_eq!(runtime_height(&d), 4);
            assert!(footer.is_none());
        }
    }

    #[test]
    fn invalid_throughput_is_omitted_without_placeholder_footer() {
        for tps in [0.0, 0.1, -1.0, f32::NAN, f32::INFINITY] {
            let mut d = data();
            d.tokens_per_second = Some(tps);
            let (rows, footer) = runtime_frame_rows(&d);
            assert_eq!(rows.len(), 1);
            assert!(footer.is_none());
        }
    }

    #[test]
    fn overview_height_counts_all_facts_including_moved_footer() {
        let mut d = data();
        d.upstream_provider = Some("fireworks".into());
        d.tokens_per_second = Some(61.7);
        let overview = render_model_info(&d, Rect::new(0, 0, 80, 8));
        assert_eq!(overview.len() as u16, overview_runtime_height(&d));
        assert_eq!(overview_runtime_height(&d), runtime_height(&d) + 1);
        d.startup_runtime_pending = true;
        d.service_tier = None;
        d.upstream_provider = None;
        d.tokens_per_second = None;
        assert_eq!(
            render_model_info(&d, Rect::new(0, 0, 80, 8)).len() as u16,
            overview_runtime_height(&d)
        );
        assert_eq!(overview_runtime_height(&d), 4);
    }

    #[test]
    fn height_matches_rendered_rows_and_omits_connection_and_session() {
        let mut d = data();
        d.upstream_provider = Some("fireworks".to_string());
        d.connection_type = Some("websocket".to_string());
        d.session_name = Some("sauropod".to_string());
        d.session_count = Some(3);
        let framed = render_model_widget(&d, Rect::new(0, 0, 30, 8));
        assert_eq!(framed.lines.len() as u16, runtime_height(&d));
        let rendered = text(framed.all_lines());
        assert!(rendered.contains("via fireworks"), "{rendered}");
        assert!(!rendered.contains("websocket"), "{rendered}");
        assert!(!rendered.contains("sauropod"), "{rendered}");
        assert!(!rendered.contains("3 sessions"), "{rendered}");
    }
}

#[cfg(test)]
mod selected_account_tests {
    use super::*;
    use crate::tui::info_widget::{AuthMethod, UsageInfo, UsageProvider};

    #[test]
    fn idle_panel_keeps_selected_identity_limits_and_unavailable_data() {
        let mut data = InfoWidgetData {
            model: Some("claude-sonnet-4-6".into()),
            provider_name: Some("Anthropic".into()),
            auth_method: AuthMethod::AnthropicOAuth,
            oauth_account_label: Some("work".into()),
            usage_info: Some(UsageInfo {
                provider: UsageProvider::Anthropic,
                available: true,
                primary_limit_label: Some("5-hour".into()),
                five_hour: 0.75,
                secondary_limit_label: Some("Weekly".into()),
                seven_day: 0.2,
                ..Default::default()
            }),
            ..Default::default()
        };
        let text = |data: &InfoWidgetData| {
            super::super::render_overview_framed(data, Rect::new(0, 0, 46, 20))
                .unwrap()
                .all_lines()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let initial = text(&data);
        for fact in [
            "Sonnet",
            "Anthropic",
            "OAuth",
            "Account work",
            "25% left",
            "80% left",
        ] {
            assert!(initial.contains(fact), "missing {fact}: {initial}");
        }
        data.oauth_account_label = Some("personal".into());
        data.usage_info.as_mut().unwrap().five_hour = 0.1;
        let switched = text(&data);
        assert!(switched.contains("Account personal"), "{switched}");
        assert!(switched.contains("90% left"), "{switched}");
        assert!(
            !switched.contains("work") && !switched.contains("25% left"),
            "{switched}"
        );
        data.usage_info.as_mut().unwrap().available = false;
        let unavailable = text(&data);
        assert!(unavailable.contains("Usage unavailable"), "{unavailable}");
        assert!(!unavailable.contains("90% left"), "{unavailable}");
        data.provider_name = Some("提供者\nlong provider".into());
        data.oauth_account_label = Some("職場👩‍💻\tlong account".into());
        for width in [0, 1, 4, 9, 20, 32, 44] {
            for row in render_model_widget(&data, Rect::new(0, 0, width, 20)).lines {
                assert!(row.width() <= width as usize, "width={width}: {row}");
                assert!(!row.to_string().chars().any(char::is_control), "{row}");
            }
        }
    }
}
