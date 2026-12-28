//! Foreground dashboard replay. Use the same scrollable chrome as a resume,
//! but keep its inputs separate from the machine running the viewer.
use super::*;
use crate::tui::ReplayFacts;

pub(super) fn sections(
    app: &dyn TuiState,
    facts: &ReplayFacts,
    width: u16,
) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
    let startup = facts.startup.as_ref();
    let server = startup.and_then(|s| s.runtime_version.as_deref());
    let client = startup.and_then(|s| s.client_version.as_deref());
    let mut main = vec![
        product_header_line(false, &["replay"]),
        endpoint_line("server: Serverless ☁".into(), server, client, width),
    ];
    if let Some(name) = app.session_display_name().filter(|s| !s.is_empty()) {
        main.push(endpoint_line(
            client_header_text(&name, crate::id::session_icon(&name), None),
            client,
            server,
            width,
        ));
    }

    let provider = app.provider_name();
    let model = app.provider_model();
    let accounts = startup.map_or(&[][..], |s| s.accounts.as_slice());
    let source = startup.map(|s| s.source.as_str());
    let served = source == Some("served");
    let active = accounts.iter().position(|a| served && a.active);
    if !model_is_placeholder(&model) && model != "unknown" {
        let route = active
            .and_then(|i| accounts.get(i))
            .filter(|a| {
                a.provider == provider || (a.provider == "anthropic" && provider == "claude")
            })
            .and_then(|a| match a.method.as_deref() {
                Some("oauth") => Some(format!("oauth:{provider}")),
                Some("api_key") => Some(format!("api-key:{provider}")),
                _ => None,
            });
        main.push(model_header_line(
            &header_model_display_name(&model, &provider),
            route.as_deref().unwrap_or(&provider),
            None,
            width.into(),
            false,
        ));
    }

    let dim = Style::default().fg(dim_color());
    let heading = match source {
        Some("served") => "Account router · accounts used in this session",
        Some("vault") => "Account router · current serverless vault",
        _ => "Account router · accounts not reported",
    };
    let mut extra = vec![Line::from(Span::styled(heading, dim))];
    let host = startup.and_then(|s| s.host.as_deref());
    let mut runtime = Line::from(Span::styled(
        host.map_or_else(|| "serverless".into(), |h| format!("serverless {h}")),
        dim,
    ));
    // This is the tenant's monthly runtime allowance, never a provider limit.
    if let Some(used) = startup
        .and_then(|s| s.monthly_used_pct)
        .filter(|p| *p <= 100)
    {
        let bar = crate::tui::info_widget::render_usage_limit_bar(
            "month",
            used,
            100 - used,
            None,
            22,
            crate::config::config().display.usage_display_used(),
        );
        if runtime.width() + 2 + bar.width() < usize::from(width) {
            runtime.spans.push(Span::raw("  "));
            runtime.spans.extend(bar.spans);
        }
    }
    extra.push(runtime);
    for (i, account) in accounts.iter().enumerate() {
        let name = &account.provider;
        let method = match account.method.as_deref() {
            Some("oauth") => "OAuth",
            Some("api_key") => "API key",
            _ => "",
        };
        let mut label = format!("{name:<9} {method}").trim_end().to_owned();
        let peers = accounts
            .iter()
            .enumerate()
            .filter(|(_, a)| a.provider == *name && a.method == account.method);
        if peers.clone().nth(1).is_some() {
            let number = peers.take_while(|(j, _)| *j <= i).count();
            label.push_str(&format!(" #{number}"));
        }
        extra.push(account_router::replay_row(label, active == Some(i)));
    }
    if let Some(dir) = app.working_dir() {
        extra.push(Line::from(Span::styled(dir, dim)));
    }
    extra.push(Line::default());
    for line in &mut extra {
        line.alignment = Some(Alignment::Left);
    }
    (
        fit_header_lines(main, width),
        fit_header_lines(extra, width),
    )
}
