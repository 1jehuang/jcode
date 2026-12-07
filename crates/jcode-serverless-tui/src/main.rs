//! `jcode-serverless-tui`: Terminal operator dashboard for the Jcode Serverless Runtime.
//!
//! Mirrors `jr-ops-tui` and `jcode-telemetry-dashboard` in layout, keybindings,
//! rounded panels, tabbed titles, and `jcode-tui-style` palette.
#![deny(unsafe_code)]

mod cost;
mod runtime;
mod widgets;

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use jcode_serverless::gateway::{
    ConnectedClientSnapshot, GatewayStatusSnapshot, HostResources, MemoryProfile, TurnSnapshot,
    VaultTenantSummary, WorkerSnapshot,
};
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::{Frame, Terminal};
use std::io::{IsTerminal, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use widgets::*;

const HELP: &str = "Jcode Serverless Runtime Dashboard (jcode-serverless-tui)

  jcode-serverless-tui [--gateway URL]   live dashboard (default http://127.0.0.1:8788)
  jcode-serverless-tui --demo            run with realistic demo telemetry
  jcode-serverless-tui --dump [WxH]      print one frame as plain text and exit (default 120x34)

Keys: tab panel · left/right tab · up/down row · z zoom · r refresh · q quit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Workers,
    Turns,
    Runtime,
}

impl Panel {
    pub const ALL: [Self; 3] = [Self::Workers, Self::Turns, Self::Runtime];

    pub fn tabs(self) -> &'static [&'static str] {
        match self {
            Self::Workers => &["Sessions", "Clients", "Workers", "Tenants"],
            Self::Turns => &["Turns", "Latency"],
            Self::Runtime => &["AWS Host", "Vault", "Auth Proxy", "Endpoints", "Cost"],
        }
    }
}

pub struct View {
    pub focus: Panel,
    pub tabs: [usize; 3],
    pub cursor: [usize; 3],
    pub zoom: bool,
}

impl Default for View {
    fn default() -> Self {
        Self {
            focus: Panel::Workers,
            tabs: [0; 3],
            cursor: [0; 3],
            zoom: false,
        }
    }
}

impl View {
    fn focus_step(&mut self, by: isize) {
        let n = Panel::ALL.len() as isize;
        self.focus = Panel::ALL[(self.focus as isize + by).rem_euclid(n) as usize];
    }

    fn tab_step(&mut self, by: isize) {
        let i = self.focus as usize;
        let n = self.focus.tabs().len() as isize;
        self.tabs[i] = (self.tabs[i] as isize + by).rem_euclid(n) as usize;
        self.cursor[i] = 0;
    }

    fn move_cursor(&mut self, by: isize) {
        let c = &mut self.cursor[self.focus as usize];
        *c = c.saturating_add_signed(by);
    }

    /// Returns false to quit, true to continue. Sets `refresh` if `r` pressed.
    fn on_key(&mut self, code: KeyCode, mods: KeyModifiers, refresh: &mut bool) -> bool {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return false,
            KeyCode::Tab => self.focus_step(1),
            KeyCode::BackTab => self.focus_step(-1),
            KeyCode::Left | KeyCode::Char('h') => self.tab_step(-1),
            KeyCode::Right | KeyCode::Char('l') => self.tab_step(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::Char('z') => self.zoom = !self.zoom,
            KeyCode::Char('r') => *refresh = true,
            _ => {}
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct AwsHostStatus {
    pub region: String,
    pub state: String,
    pub instance_id: Option<String>,
    pub name: Option<String>,
    pub instance_type: Option<String>,
    pub public_ip: Option<String>,
    pub az: Option<String>,
    pub detail: String,
}

pub fn fetch_aws_host() -> AwsHostStatus {
    let configured_region = jcode_env::command("aws")
        .args(["configure", "get", "region"])
        .output();
    let region = match configured_region {
        Ok(output) if output.status.success() => match String::from_utf8(output.stdout) {
            Ok(region) if !region.trim().is_empty() => region.trim().to_string(),
            Ok(_) => "us-east-1".to_string(),
            Err(error) => {
                eprintln!("invalid AWS region output, using us-east-1: {error}");
                "us-east-1".to_string()
            }
        },
        Ok(output) => {
            eprintln!(
                "AWS region lookup failed ({}), using us-east-1",
                output.status
            );
            "us-east-1".to_string()
        }
        Err(error) => {
            eprintln!("AWS region lookup unavailable, using us-east-1: {error}");
            "us-east-1".to_string()
        }
    };

    let region = ["AWS_REGION", "AWS_DEFAULT_REGION"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|v| !v.trim().is_empty())
        .unwrap_or(region);
    let out = match jcode_env::command("aws")
        .args([
            "ec2",
            "describe-instances",
            "--region",
            &region,
            "--output",
            "json",
        ])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        Ok(o) => {
            return AwsHostStatus {
                region,
                state: "error".to_string(),
                instance_id: None,
                name: None,
                instance_type: None,
                public_ip: None,
                az: None,
                detail: String::from_utf8_lossy(&o.stderr).trim().to_string(),
            };
        }
        Err(e) => {
            return AwsHostStatus {
                region,
                state: "error".to_string(),
                instance_id: None,
                name: None,
                instance_type: None,
                public_ip: None,
                az: None,
                detail: format!("aws cli error: {e}"),
            };
        }
    };

    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out)
        && let Some(reservations) = v["Reservations"].as_array()
    {
        for res in reservations {
            if let Some(instances) = res["Instances"].as_array() {
                for inst in instances {
                    let mut name = String::new();
                    if let Some(tags) = inst["Tags"].as_array() {
                        for t in tags {
                            if t["Key"].as_str() == Some("Name") {
                                name = t["Value"].as_str().unwrap_or("").to_string();
                            }
                        }
                    }
                    let lower = name.to_ascii_lowercase();
                    if lower.starts_with("runtime-")
                        || lower.contains("serverless")
                        || lower.contains("jcode-runtime")
                    {
                        return AwsHostStatus {
                            region,
                            state: inst["State"]["Name"]
                                .as_str()
                                .unwrap_or("unknown")
                                .to_string(),
                            instance_id: inst["InstanceId"].as_str().map(String::from),
                            name: Some(name),
                            instance_type: inst["InstanceType"].as_str().map(String::from),
                            public_ip: inst["PublicIpAddress"].as_str().map(String::from),
                            az: inst["Placement"]["AvailabilityZone"]
                                .as_str()
                                .map(String::from),
                            detail: "Matched EC2 host".to_string(),
                        };
                    }
                }
            }
        }
    }

    AwsHostStatus {
        region: region.clone(),
        state: "not_provisioned".to_string(),
        instance_id: None,
        name: None,
        instance_type: None,
        public_ip: None,
        az: None,
        detail: format!("No EC2 instance named *serverless* or *jcode-runtime* in {region} yet"),
    }
}

#[derive(Clone)]
pub struct DashboardState {
    pub gateway_url: String,
    pub demo: bool,
    pub snapshot: Option<GatewayStatusSnapshot>,
    pub aws_host: Option<AwsHostStatus>,
    pub last_error: Option<String>,
    pub last_fetch_unix_s: u64,
    pub poll_count: u64,
}

fn now_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn demo_snapshot() -> GatewayStatusSnapshot {
    let now = now_unix_s();
    GatewayStatusSnapshot {
        ok: true,
        version: "v1.2.2".to_string(),
        binary_updated_at_unix_s: Some(now.saturating_sub(420)),
        uptime_secs: 14_820,
        proxy_endpoint: "http://127.0.0.1:8787".to_string(),
        storage_root: "/var/lib/jcode-serverless".to_string(),
        active_turns: 1,
        working_sessions: Some(vec![("jeremy".into(), "sess_jcode_main".into())]),
        total_turns: 184,
        failed_turns: 3,
        auth_rejections: 1,
        total_worker_connections: 19,
        tenants_seen: 4,
        resumed_on_boot: 0,
        active_workers: vec![
            WorkerSnapshot {
                tenant_id: "jeremy".to_string(),
                session_id: "sess_jcode_main".to_string(),
                workdir: Some("/home/jeremy/jcode".to_string()),
                connected_at_unix_s: now.saturating_sub(4120),
            },
            WorkerSnapshot {
                tenant_id: "jeremy".to_string(),
                session_id: "sess_justrust".to_string(),
                workdir: Some("/home/jeremy/justrust".to_string()),
                connected_at_unix_s: now.saturating_sub(910),
            },
            WorkerSnapshot {
                tenant_id: "team-ci".to_string(),
                session_id: "sess_pr_2441".to_string(),
                workdir: Some("/home/runner/work/jcode".to_string()),
                connected_at_unix_s: now.saturating_sub(145),
            },
        ],
        recent_turns: vec![
            TurnSnapshot {
                tenant_id: "jeremy".to_string(),
                session_id: "sess_jcode_main".to_string(),
                provider: "anthropic".to_string(),
                latency_ms: 1420,
                ok: true,
                status: "200 OK".to_string(),
                at_unix_s: now.saturating_sub(12),
            },
            TurnSnapshot {
                tenant_id: "jeremy".to_string(),
                session_id: "sess_justrust".to_string(),
                provider: "openai".to_string(),
                latency_ms: 890,
                ok: true,
                status: "200 OK".to_string(),
                at_unix_s: now.saturating_sub(48),
            },
            TurnSnapshot {
                tenant_id: "team-ci".to_string(),
                session_id: "sess_pr_2441".to_string(),
                provider: "anthropic".to_string(),
                latency_ms: 3120,
                ok: false,
                status: "502 Bad Gateway".to_string(),
                at_unix_s: now.saturating_sub(110),
            },
            TurnSnapshot {
                tenant_id: "jeremy".to_string(),
                session_id: "sess_jcode_main".to_string(),
                provider: "anthropic".to_string(),
                latency_ms: 1180,
                ok: true,
                status: "200 OK".to_string(),
                at_unix_s: now.saturating_sub(195),
            },
        ],
        host: Some(HostResources {
            cpu_pct: 6,
            mem_used_mb: 412,
            mem_total_mb: 1980,
            disk_used_gb: 2.4,
            disk_total_gb: 7.7,
            load_1m: 0.08,
            disk_profile: Some(jcode_serverless::gateway::DiskProfile {
                storage_kib: Some(384),
                logs_kib: Some(32 * 1024),
                runtime_kib: Some(96 * 1024),
            }),
            memory_profile: Some(MemoryProfile {
                gateway_rss_mb: 48,
                auth_proxy_rss_mb: 12,
                caddy_rss_mb: 34,
                session_data_kb: 128,
                other_rss_mb: 318,
            }),
        }),
        closed_sessions: vec![jcode_serverless::gateway::ClosedSessionSnapshot {
            tenant_id: "jeremy".into(),
            session_id: "sess_previous".into(),
            closed_at_unix_s: Some(now.saturating_sub(300)),
        }],
        connected_clients: vec![
            ConnectedClientSnapshot {
                id: "client-1".to_string(),
                kind: "tui-client".to_string(),
                tenant_id: "jeremy".to_string(),
                session_id: "sess_jcode_main".to_string(),
                detail: "/tmp/jcode-runtime-1.sock".to_string(),
            },
            ConnectedClientSnapshot {
                id: "worker:sess_jcode_main".to_string(),
                kind: "exec-worker".to_string(),
                tenant_id: "jeremy".to_string(),
                session_id: "sess_jcode_main".to_string(),
                detail: "/home/jeremy/jcode".to_string(),
            },
        ],
        vault: vec![VaultTenantSummary {
            tenant_id: "jeremy".to_string(),
            providers: vec!["anthropic".to_string(), "openai".to_string()],
            email: Some("jeremy@example.com".to_string()),
        }],
    }
}

pub fn load_admin_token() -> Result<Option<String>> {
    match jcode_env::var("JCODE_ADMIN_TOKEN") {
        Ok(tok) if !tok.trim().is_empty() => return Ok(Some(tok.trim().to_string())),
        Ok(_) | Err(std::env::VarError::NotPresent) => {}
        Err(error) => return Err(error).context("read JCODE_ADMIN_TOKEN"),
    }
    let Some(home) = jcode_env::var_os("HOME") else {
        return Ok(None);
    };
    let env_path = std::path::PathBuf::from(home).join(".config/jcode/serverless-admin.env");
    let raw = match std::fs::read_to_string(&env_path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", env_path.display())),
    };
    for line in raw.lines() {
        if let Some(rest) = line.trim().strip_prefix("JCODE_ADMIN_TOKEN=") {
            let val = rest.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                return Ok(Some(val.to_string()));
            }
        }
    }
    Ok(None)
}

pub fn fetch_status(gateway_url: &str, admin_token: Option<&str>) -> Result<GatewayStatusSnapshot> {
    if gateway_url.starts_with("https://") {
        let url = format!("{}/v1/admin/status", gateway_url.trim_end_matches('/'));
        let mut cmd = jcode_env::command("curl");
        cmd.args(["-skfS", "--max-time", "2"]);
        if let Some(tok) = admin_token {
            cmd.args([
                "-H",
                &format!("{}: {tok}", jcode_serverless::gateway::ADMIN_TOKEN_HEADER),
            ]);
        }
        cmd.arg(&url);
        let out = cmd.output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            anyhow::bail!(
                "{}",
                if err.is_empty() {
                    "https request failed".to_string()
                } else {
                    err
                }
            );
        }
        return Ok(serde_json::from_slice(&out.stdout)?);
    }

    let addr = gateway_url
        .strip_prefix("http://")
        .unwrap_or(gateway_url)
        .trim_end_matches('/');
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut req = format!("GET /v1/admin/status HTTP/1.1\r\nHost: {addr}\r\n");
    if let Some(tok) = admin_token {
        req.push_str(&format!(
            "{}: {tok}\r\n",
            jcode_serverless::gateway::ADMIN_TOKEN_HEADER
        ));
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw)?;
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("malformed HTTP response"))?;
    if !head.starts_with("HTTP/1.1 200") {
        anyhow::bail!(
            "gateway returned {}",
            head.lines().next().unwrap_or("error")
        );
    }
    Ok(serde_json::from_str(body)?)
}

fn panel_block(panel: Panel, view: &View) -> Block<'static> {
    let focused = view.focus == panel;
    let active_tab = view.tabs[panel as usize];
    let mut title_spans: Spans = vec![s(" ", BORDER)];
    for (idx, label) in panel.tabs().iter().enumerate() {
        if idx > 0 {
            title_spans.push(s(" · ", FAINT));
        }
        if idx == active_tab {
            title_spans.push(bold(*label, if focused { ACCENT } else { HEADER }));
        } else {
            title_spans.push(s(*label, MUTED));
        }
    }
    title_spans.push(s(" ", BORDER));
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if focused { ACCENT } else { BORDER }))
        .title(Line::from(title_spans))
}

fn render_header(frame: &mut Frame, area: Rect, state: &DashboardState) {
    let w = area.width.saturating_sub(2) as usize;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .title(Line::from(vec![
            s(" ", BORDER),
            bold("Jcode Serverless Runtime", HEADER),
            s(" ", BORDER),
        ]));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut row1: Spans = Vec::new();
    if state.demo {
        row1.extend(pill("Demo", Tone::Warn));
    } else if state.snapshot.is_some() {
        let pulse = if state.poll_count % 2 == 0 {
            "Online"
        } else {
            "Online ·"
        };
        row1.extend(pill(pulse, Tone::Ok));
    } else {
        row1.extend(pill("Offline", Tone::Bad));
    }
    row1.push(s("  ", INK));
    row1.push(s(state.gateway_url.clone(), MUTED));
    if let Some(snap) = &state.snapshot {
        if !snap.version.is_empty() {
            row1.push(s("  ·  ", FAINT));
            row1.push(bold(snap.version.clone(), ACCENT));
        }
        if let Some(updated_at) = snap.binary_updated_at_unix_s {
            let ago = now_unix_s().saturating_sub(updated_at);
            row1.push(s(format!(" (updated {} ago)", fmt_uptime(ago)), MUTED));
        }
    }
    if !state.demo && state.last_fetch_unix_s > 0 {
        let age = now_unix_s().saturating_sub(state.last_fetch_unix_s);
        row1.push(s(format!("  ·  live 1s ({age}s)"), FAINT));
    }

    let mut row2: Spans = Vec::new();
    if let Some(snap) = &state.snapshot {
        let ok_pct = if snap.total_turns == 0 {
            100
        } else {
            (((snap.total_turns - snap.failed_turns) * 100) / snap.total_turns) as u8
        };
        let active_sessions = live_sessions(snap).len();
        row2.push(s("uptime ", MUTED));
        row2.push(bold(fmt_uptime(snap.uptime_secs), INK));
        row2.push(s("  ·  sessions ", MUTED));
        row2.push(bold(active_sessions.to_string(), ACCENT));
        row2.push(s("  ·  clients ", MUTED));
        row2.push(bold(snap.connected_clients.len().to_string(), GOOD));
        row2.push(s("  ·  workers ", MUTED));
        row2.push(bold(snap.active_workers.len().to_string(), ACCENT));
        row2.push(s("  ·  turns ", MUTED));
        row2.push(bold(
            format!("{}/{}", snap.active_turns, snap.total_turns),
            INK,
        ));
        row2.push(s("  ·  tenants ", MUTED));
        row2.push(bold(snap.tenants_seen.to_string(), INK));
        row2.push(s("  ·  success ", MUTED));
        row2.extend(limit_bar(ok_pct, 10));
    } else if let Some(err) = &state.last_error {
        row2.push(s(format!("error: {err}"), BAD));
    } else {
        row2.push(s("waiting for gateway status…", MUTED));
    }

    let lines = vec![fit_line(row1, w), fit_line(row2, w)];
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Socket peers in the Clients tab do not identify an actual runtime session.
fn live_sessions(snap: &GatewayStatusSnapshot) -> std::collections::BTreeSet<(&str, &str)> {
    snap.active_workers
        .iter()
        .map(|c| (c.tenant_id.as_str(), c.session_id.as_str()))
        .chain(
            snap.connected_clients
                .iter()
                .filter(|c| !c.session_id.starts_with("sock:"))
                .map(|c| (c.tenant_id.as_str(), c.session_id.as_str())),
        )
        .chain(
            snap.working_sessions
                .iter()
                .flatten()
                .map(|(t, s)| (t.as_str(), s.as_str())),
        )
        .collect()
}

fn session_lines(
    snap: &GatewayStatusSnapshot,
    width: usize,
    height: usize,
    cursor: usize,
    focused: bool,
    now: u64,
) -> Vec<Line<'static>> {
    let mut lines = vec![fit_line(vec![bold("SESSION STATUS", HEADER)], width)];
    let live = live_sessions(snap);
    // Old gateways only report recent turns. They establish session identity, not time of closure.
    let mut offline = std::collections::BTreeMap::new();
    for t in &snap.recent_turns {
        offline.insert((t.tenant_id.as_str(), t.session_id.as_str()), None);
    }
    for c in &snap.closed_sessions {
        offline.insert(
            (c.tenant_id.as_str(), c.session_id.as_str()),
            c.closed_at_unix_s,
        );
    }
    offline.retain(|key, _| !live.contains(key));
    let mut offline: Vec<_> = offline.into_iter().collect();
    offline.sort_by_key(|(_, ended)| std::cmp::Reverse(*ended));
    let count = live.len() + offline.len();
    if count == 0 {
        lines.push(fit_line(vec![s("No sessions recorded.", MUTED)], width));
        return lines;
    }
    let selected = cursor.min(count - 1);
    let first = (selected + 1).saturating_sub(height);
    for (idx, ((tenant, session), status, age)) in live
        .into_iter()
        .map(|key| (key, "live", "-".into()))
        .chain(offline.into_iter().map(|(key, ended)| match ended {
            Some(ts) => (key, "closed", fmt_uptime(now.saturating_sub(ts))),
            None => (key, "offline", "unknown".into()),
        }))
        .enumerate()
        .skip(first)
        .take(height)
    {
        let (label, color) = match status {
            "live"
                if snap
                    .working_sessions
                    .iter()
                    .flatten()
                    .any(|(t, s)| t == tenant && s == session) =>
            {
                static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
                let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let frame = (START.get_or_init(Instant::now).elapsed().as_millis() / 150)
                    % frames.len() as u128;
                (format!("{} Working", frames[frame as usize]), GOOD)
            }
            "live" if snap.working_sessions.is_some() || snap.active_turns == 0 => {
                ("● Idle".into(), INK)
            }
            "live" => ("● Connected".into(), INK),
            "closed" => (format!("Closed {age} ago"), MUTED),
            _ => ("Offline · close time unknown".into(), MUTED),
        };
        let mut line = fit_line(
            vec![
                s(label, color),
                s(format!("  {}", tenant_email(snap, tenant)), MUTED),
            ],
            width,
        );
        if focused && idx == selected {
            line = line.style(Style::default().bg(SELECTION));
        }
        lines.push(line);
    }
    lines
}

fn render_workers(frame: &mut Frame, area: Rect, view: &View, state: &DashboardState) {
    let block = panel_block(Panel::Workers, view);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let tab = view.tabs[Panel::Workers as usize];
    let focused = view.focus == Panel::Workers;
    let cursor = view.cursor[Panel::Workers as usize];

    let mut lines: Vec<Line<'static>> = Vec::new();
    let Some(snap) = &state.snapshot else {
        lines.push(fit_line(vec![s("No gateway telemetry yet.", MUTED)], w));
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    };

    if tab == 0 {
        lines = session_lines(
            snap,
            w,
            inner.height.saturating_sub(1) as usize,
            cursor,
            focused,
            now_unix_s(),
        );
    } else if tab == 1 {
        lines.push(fit_line(
            vec![bold(
                "STATUS  KIND         TENANT EMAIL             SESSION          TARGET",
                HEADER,
            )],
            w,
        ));
        if snap.connected_clients.is_empty() {
            lines.push(fit_line(vec![s("No clients connected.", MUTED)], w));
        } else {
            let selected = cursor.min(snap.connected_clients.len().saturating_sub(1));
            for (idx, client) in snap.connected_clients.iter().enumerate() {
                let mut row: Spans = Vec::new();
                row.extend(pill("live ", Tone::Ok));
                let tenant_label = tenant_email(snap, &client.tenant_id);
                row.push(s(
                    format!(
                        " {:<12} {:<24} {:<16} ",
                        clip_str(&client.kind, 12),
                        clip_str(tenant_label, 24),
                        clip_str(&client.session_id, 16)
                    ),
                    INK,
                ));
                row.push(s(client.detail.clone(), MUTED));
                let mut line = fit_line(row, w);
                if focused && idx == selected {
                    line = line.style(Style::default().bg(SELECTION));
                }
                lines.push(line);
            }
        }
    } else if tab == 2 {
        lines.push(fit_line(
            vec![bold(
                "STATUS  TENANT EMAIL             SESSION          WORKDIR",
                HEADER,
            )],
            w,
        ));
        if snap.active_workers.is_empty() {
            lines.push(fit_line(
                vec![s("No reverse-connected exec-workers attached.", MUTED)],
                w,
            ));
        } else {
            let selected = cursor.min(snap.active_workers.len().saturating_sub(1));
            for (idx, worker) in snap.active_workers.iter().enumerate() {
                let mut row: Spans = Vec::new();
                row.extend(pill("live ", Tone::Ok));
                let tenant_label = tenant_email(snap, &worker.tenant_id);
                row.push(s(
                    format!(
                        " {:<24} {:<16} ",
                        clip_str(tenant_label, 24),
                        clip_str(&worker.session_id, 16)
                    ),
                    INK,
                ));
                row.push(s(
                    worker.workdir.clone().unwrap_or_else(|| "-".to_string()),
                    MUTED,
                ));
                let mut line = fit_line(row, w);
                if focused && idx == selected {
                    line = line.style(Style::default().bg(SELECTION));
                }
                lines.push(line);
            }
        }
    } else {
        lines.push(fit_line(
            vec![
                s("Unique tenants seen: ", MUTED),
                bold(snap.tenants_seen.to_string(), INK),
            ],
            w,
        ));
        lines.push(fit_line(
            vec![
                s("Total worker attaches: ", MUTED),
                bold(snap.total_worker_connections.to_string(), GOOD),
            ],
            w,
        ));
        lines.push(fit_line(
            vec![
                s("Auth rejections: ", MUTED),
                bold(
                    snap.auth_rejections.to_string(),
                    if snap.auth_rejections > 0 { WARN } else { GOOD },
                ),
            ],
            w,
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_turns(frame: &mut Frame, area: Rect, view: &View, state: &DashboardState) {
    let block = panel_block(Panel::Turns, view);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let tab = view.tabs[Panel::Turns as usize];
    let focused = view.focus == Panel::Turns;
    let cursor = view.cursor[Panel::Turns as usize];

    let mut lines: Vec<Line<'static>> = Vec::new();
    let Some(snap) = &state.snapshot else {
        lines.push(fit_line(vec![s("No turn history yet.", MUTED)], w));
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    };

    if tab == 0 {
        lines.push(fit_line(
            vec![bold(
                "STATE   TENANT EMAIL             SESSION          PROVIDER    LATENCY",
                HEADER,
            )],
            w,
        ));
        if snap.recent_turns.is_empty() {
            lines.push(fit_line(vec![s("No turns executed yet.", MUTED)], w));
        } else {
            let turns: Vec<&TurnSnapshot> = snap.recent_turns.iter().rev().collect();
            let selected = cursor.min(turns.len().saturating_sub(1));
            for (idx, t) in turns.iter().enumerate() {
                let mut row: Spans = Vec::new();
                row.extend(pill(
                    if t.ok { "ok   " } else { "err  " },
                    if t.ok { Tone::Ok } else { Tone::Bad },
                ));
                let tenant_label = tenant_email(snap, &t.tenant_id);
                row.push(s(
                    format!(
                        " {:<24} {:<16} {:<11} {}ms",
                        clip_str(tenant_label, 24),
                        clip_str(&t.session_id, 16),
                        clip_str(&t.provider, 11),
                        t.latency_ms
                    ),
                    INK,
                ));
                let mut line = fit_line(row, w);
                if focused && idx == selected {
                    line = line.style(Style::default().bg(SELECTION));
                }
                lines.push(line);
            }
        }
    } else {
        let avg_ms = if snap.recent_turns.is_empty() {
            0
        } else {
            snap.recent_turns.iter().map(|t| t.latency_ms).sum::<u64>()
                / snap.recent_turns.len() as u64
        };
        let max_ms = snap
            .recent_turns
            .iter()
            .map(|t| t.latency_ms)
            .max()
            .unwrap_or(0);
        lines.push(fit_line(
            vec![
                s("Total turns: ", MUTED),
                bold(snap.total_turns.to_string(), INK),
                s("   Failed: ", MUTED),
                bold(
                    snap.failed_turns.to_string(),
                    if snap.failed_turns > 0 { BAD } else { GOOD },
                ),
            ],
            w,
        ));
        lines.push(fit_line(
            vec![
                s("Avg latency: ", MUTED),
                bold(format!("{avg_ms}ms"), ACCENT),
                s("   Max latency: ", MUTED),
                bold(format!("{max_ms}ms"), WARN),
            ],
            w,
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_runtime(frame: &mut Frame, area: Rect, view: &View, state: &DashboardState) {
    let block = panel_block(Panel::Runtime, view);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let tab = view.tabs[Panel::Runtime as usize];

    let mut lines: Vec<Line<'static>> = Vec::new();
    if tab == 0 {
        if let Some(host) = &state.aws_host {
            let (label, tone) = match host.state.as_str() {
                "running" => ("Running", Tone::Ok),
                "pending" | "stopping" => (host.state.as_str(), Tone::Warn),
                "stopped" => ("Stopped", Tone::Plain),
                "not_provisioned" => ("Not provisioned", Tone::Plain),
                _ => ("Error", Tone::Bad),
            };
            let mut row = vec![s("AWS EC2 Host: ", MUTED)];
            row.extend(pill(label, tone));
            row.push(s(format!("  (region {})", host.region), MUTED));
            if let Some(summary) = cost::summary(host) {
                row.push(s(summary, MUTED));
            }
            lines.push(fit_line(row, w));
            if let Some(id) = &host.instance_id {
                lines.push(fit_line(
                    vec![
                        s("Instance:     ", MUTED),
                        bold(id.clone(), INK),
                        s(
                            format!(
                                "  {}  ·  {}",
                                host.instance_type.as_deref().unwrap_or("-"),
                                host.az.as_deref().unwrap_or("-")
                            ),
                            MUTED,
                        ),
                    ],
                    w,
                ));
                lines.push(fit_line(
                    vec![
                        s("Public IP:    ", MUTED),
                        bold(
                            host.public_ip.clone().unwrap_or_else(|| "-".to_string()),
                            ACCENT,
                        ),
                        s(
                            format!("  name: {}", host.name.as_deref().unwrap_or("-")),
                            MUTED,
                        ),
                    ],
                    w,
                ));
            } else {
                lines.push(fit_line(vec![s(host.detail.clone(), MUTED)], w));
            }
        } else {
            lines.push(fit_line(vec![s("Checking AWS EC2 host status…", MUTED)], w));
        }

        if let Some(snap) = &state.snapshot
            && let Some(res) = &snap.host
        {
            let cpu_left = 100u8.saturating_sub(res.cpu_pct);
            let mem_used_pct = if res.mem_total_mb == 0 {
                0
            } else {
                ((res.mem_used_mb * 100) / res.mem_total_mb).min(100) as u8
            };
            let mem_left = 100u8.saturating_sub(mem_used_pct);
            let disk_used_pct = if res.disk_total_gb <= 0.01 {
                0
            } else {
                ((res.disk_used_gb / res.disk_total_gb) * 100.0).clamp(0.0, 100.0) as u8
            };
            let disk_left = 100u8.saturating_sub(disk_used_pct);

            let mut cpu_row = vec![s("CPU:          ", MUTED)];
            cpu_row.extend(limit_bar(cpu_left, 12));
            cpu_row.push(s(
                format!("  ({}% used · load {:.2})", res.cpu_pct, res.load_1m),
                MUTED,
            ));
            lines.push(fit_line(cpu_row, w));

            let mut ram_row = vec![s("RAM:          ", MUTED)];
            ram_row.extend(limit_bar(mem_left, 12));
            ram_row.push(s(
                format!(
                    "  ({} / {} MB · {}% used)",
                    res.mem_used_mb, res.mem_total_mb, mem_used_pct
                ),
                MUTED,
            ));
            lines.push(fit_line(ram_row, w));

            let mut disk_row = vec![s("Disk:         ", MUTED)];
            disk_row.extend(limit_bar(disk_left, 12));
            disk_row.push(s(
                format!(
                    "  ({:.1} / {:.1} GB · {}% used)",
                    res.disk_used_gb, res.disk_total_gb, disk_used_pct
                ),
                MUTED,
            ));
            lines.push(fit_line(disk_row, w));

            if let Some(prof) = &res.memory_profile {
                lines.push(fit_line(
                    vec![
                        s("RAM Profile:  ", MUTED),
                        s("gateway ", FAINT),
                        bold(format!("{}MB", prof.gateway_rss_mb), ACCENT),
                        s(" · auth-proxy ", FAINT),
                        bold(format!("{}MB", prof.auth_proxy_rss_mb), GOOD),
                        s(" · caddy ", FAINT),
                        bold(format!("{}MB", prof.caddy_rss_mb), INK),
                        s(" · sessions ", FAINT),
                        bold(format!("{}KB", prof.session_data_kb), INK),
                        s(" · OS/other ", FAINT),
                        s(format!("{}MB", prof.other_rss_mb), MUTED),
                    ],
                    w,
                ));
            }
            let mut row = vec![s("Disk Profile: ", MUTED)];
            if let Some(profile) = &res.disk_profile {
                for (label, size) in [
                    ("storage ", profile.storage_kib),
                    (" · logs ", profile.logs_kib),
                    (" · runtime ", profile.runtime_kib),
                ] {
                    row.push(s(label, FAINT));
                    row.push(bold(
                        match size {
                            Some(kib) if kib < 1024 => format!("{kib}KiB"),
                            Some(kib) => format!("{:.1}MiB", kib as f64 / 1024.0),
                            None => "n/a".into(),
                        },
                        INK,
                    ));
                }
            } else {
                row.push(s("Unavailable", MUTED));
            }
            lines.push(fit_line(row, w));
        }
    } else if tab == 1 {
        if let Some(snap) = &state.snapshot {
            let total_keys: usize = snap.vault.iter().map(|v| v.providers.len()).sum();
            let mut hdr = vec![s("BYOK Vault: ", MUTED)];
            if snap.vault.is_empty() {
                hdr.extend(pill("Empty", Tone::Plain));
            } else {
                hdr.extend(pill("Active", Tone::Ok));
            }
            hdr.push(s(
                format!(
                    "  ·  {} tenant(s)  ·  {} provider key(s)",
                    snap.vault.len(),
                    total_keys
                ),
                MUTED,
            ));
            lines.push(fit_line(hdr, w));
            if snap.vault.is_empty() {
                lines.push(fit_line(
                    vec![s("No BYOK credentials imported into AuthProxy yet.", MUTED)],
                    w,
                ));
            } else {
                lines.push(fit_line(
                    vec![bold(
                        "TENANT EMAIL                         STORED PROVIDERS",
                        HEADER,
                    )],
                    w,
                ));
                for entry in snap.vault.iter().take(8) {
                    let label = tenant_email(snap, &entry.tenant_id);
                    lines.push(fit_line(
                        vec![
                            s(format!("{:<36} ", clip_str(label, 36)), INK),
                            bold(entry.providers.join(", "), ACCENT),
                        ],
                        w,
                    ));
                }
            }
        } else {
            lines.push(fit_line(vec![s("Disconnected from gateway.", MUTED)], w));
        }
    } else if tab == 2 {
        if let Some(snap) = &state.snapshot {
            lines.push(fit_line(
                vec![
                    s("Auth Proxy:   ", MUTED),
                    bold(snap.proxy_endpoint.clone(), INK),
                ],
                w,
            ));
            lines.push(fit_line(
                vec![
                    s("Tenant Store: ", MUTED),
                    s(snap.storage_root.clone(), INK),
                ],
                w,
            ));
            lines.push(fit_line(
                vec![
                    s("Secret Model: ", MUTED),
                    s("zero secrets in gateway (out-of-process AuthProxy)", GOOD),
                ],
                w,
            ));
        } else {
            lines.push(fit_line(vec![s("Disconnected from gateway.", MUTED)], w));
        }
    } else if tab == 4 {
        lines.extend(cost::lines(state.aws_host.as_ref(), w));
    } else {
        lines.push(fit_line(
            vec![s("GET  /health", GOOD), s("  liveness probe", MUTED)],
            w,
        ));
        lines.push(fit_line(
            vec![
                s("GET  /v1/admin/status", GOOD),
                s("  live runtime telemetry", MUTED),
            ],
            w,
        ));
        lines.push(fit_line(
            vec![
                s("POST /v1/sessions/:id/worker", ACCENT),
                s("  reverse exec-worker upgrade", MUTED),
            ],
            w,
        ));
        lines.push(fit_line(
            vec![
                s("POST /v1/sessions/:id/turn", ACCENT),
                s("  live agent loop turn", MUTED),
            ],
            w,
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_footer(frame: &mut Frame, area: Rect, view: &View) {
    let w = area.width as usize;
    let zoom_label = if view.zoom { "unzoom" } else { "zoom" };
    let line = fit_line(
        vec![
            bold("tab", HEADER),
            s(" panel · ", MUTED),
            bold("h/l", HEADER),
            s(" tab · ", MUTED),
            bold("j/k", HEADER),
            s(" row · ", MUTED),
            bold("z", HEADER),
            s(format!(" {zoom_label} · "), MUTED),
            bold("r", HEADER),
            s(" refresh · ", MUTED),
            bold("q", HEADER),
            s(" quit", MUTED),
        ],
        w,
    );
    frame.render_widget(Paragraph::new(line), area);
}

fn tenant_email<'a>(snapshot: &'a GatewayStatusSnapshot, tenant_id: &str) -> &'a str {
    snapshot
        .vault
        .iter()
        .find(|entry| entry.tenant_id == tenant_id)
        .and_then(|entry| entry.email.as_deref())
        .map(str::trim)
        .filter(|email| !email.is_empty())
        .unwrap_or("Email unavailable")
}

pub fn draw(frame: &mut Frame, view: &View, state: &DashboardState) {
    let root = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(8),
        Constraint::Length(1),
    ])
    .split(frame.area());

    render_header(frame, root[0], state);

    if view.zoom {
        match view.focus {
            Panel::Workers => render_workers(frame, root[1], view, state),
            Panel::Turns => render_turns(frame, root[1], view, state),
            Panel::Runtime => render_runtime(frame, root[1], view, state),
        }
    } else {
        let body = Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(root[1]);
        let top = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(body[0]);
        render_workers(frame, top[0], view, state);
        render_turns(frame, top[1], view, state);
        render_runtime(frame, body[1], view, state);
    }

    render_footer(frame, root[2], view);
}

pub fn dump(view: &View, state: &DashboardState, width: u16, height: u16) -> Result<String> {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|f| draw(f, view, state))?;
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    Ok(out)
}

fn main() -> Result<()> {
    runtime::run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_labels_use_email_and_never_fall_back_to_ids() {
        let mut snapshot = demo_snapshot();
        assert_eq!(tenant_email(&snapshot, "jeremy"), "jeremy@example.com");
        assert_eq!(
            tenant_email(&snapshot, "opaque-tenant-id"),
            "Email unavailable"
        );
        snapshot.vault[0].email = Some("  ".into());
        assert_eq!(tenant_email(&snapshot, "jeremy"), "Email unavailable");
    }

    #[test]
    fn all_tenant_tables_render_email_instead_of_opaque_ids() {
        let mut snapshot = demo_snapshot();
        for client in &mut snapshot.connected_clients {
            client.tenant_id = "opaque-private-id".into();
        }
        for worker in &mut snapshot.active_workers {
            worker.tenant_id = "opaque-private-id".into();
        }
        for turn in &mut snapshot.recent_turns {
            turn.tenant_id = "opaque-private-id".into();
        }
        snapshot.vault = vec![VaultTenantSummary {
            tenant_id: "opaque-private-id".into(),
            email: Some("operator@example.com".into()),
            providers: vec!["anthropic".into()],
        }];
        let mut state = DashboardState {
            snapshot: Some(snapshot),
            gateway_url: "demo".into(),
            demo: true,
            aws_host: None,
            last_error: None,
            last_fetch_unix_s: 0,
            poll_count: 1,
        };
        for (panel, tab) in [
            (Panel::Workers, 0),
            (Panel::Workers, 1),
            (Panel::Workers, 2),
            (Panel::Turns, 0),
            (Panel::Runtime, 1),
        ] {
            let mut view = View {
                focus: panel,
                zoom: true,
                ..View::default()
            };
            view.tabs[panel as usize] = tab;
            let output = dump(&view, &state, 120, 34).unwrap();
            assert!(output.contains("operator@example.com"), "{output}");
            assert!(!output.contains("opaque-private-id"));
        }
        state.snapshot.as_mut().unwrap().vault[0].email = None;
        let output = dump(&View::default(), &state, 120, 34).unwrap();
        assert!(output.contains("Email unavailable"));
        assert!(!output.contains("opaque-private-id"));
    }

    #[test]
    fn sessions_show_exact_age_or_unknown_and_scroll_past_live_rows() {
        let mut snap = demo_snapshot();
        snap.closed_sessions[0].closed_at_unix_s = Some(100);
        snap.recent_turns[0].session_id = "legacy_session".into();
        let rows: Vec<_> = session_lines(&snap, 90, 40, 0, true, 225)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            rows.iter().filter(|line| line.contains("Working")).count(),
            1
        );
        assert!(rows.iter().any(|line| line.contains("Idle")));
        assert!(rows.iter().all(|line| !line.contains("sess_")));
        assert!(rows.iter().any(|line| line.contains("Closed 2m 5s ago")));
        let scrolled = session_lines(&snap, 55, 1, usize::MAX, true, 225);
        assert_eq!(scrolled.len(), 2);
        let last = scrolled[1].to_string();
        assert!(
            last.contains("Offline") && last.contains("unknown"),
            "{last}"
        );
    }

    #[test]
    fn dump_renders_cleanly_at_standard_and_narrow_widths() {
        let state = DashboardState {
            gateway_url: "http://ec2-serverless.internal:8788".to_string(),
            demo: true,
            snapshot: Some(demo_snapshot()),
            aws_host: Some(AwsHostStatus {
                region: "us-east-1".to_string(),
                state: "not_provisioned".to_string(),
                instance_id: None,
                name: None,
                instance_type: None,
                public_ip: None,
                az: None,
                detail: "No EC2 instance named *serverless* yet".to_string(),
            }),
            last_error: None,
            last_fetch_unix_s: now_unix_s(),
            poll_count: 1,
        };
        let view = View::default();

        let wide = dump(&view, &state, 120, 34).unwrap();
        assert!(wide.contains("Jcode Serverless Runtime"));
        assert!(wide.contains("Workers"));
        assert!(wide.contains("Turns"));
        assert!(wide.contains("AWS Host"));
        assert!(wide.contains("Disk Profile: storage 384KiB · logs 32.0MiB · runtime 96.0MiB"));
        assert!(wide.contains("jeremy@example.com"));
        assert_eq!(wide.lines().count(), 34);

        // Narrow terminal: must still render exact line count with zero wrapping panics.
        let narrow = dump(&view, &state, 60, 24).unwrap();
        assert_eq!(narrow.lines().count(), 24);

        let mut state = state;
        let snap = state.snapshot.as_mut().unwrap();
        let mut legacy = serde_json::to_value(&*snap).unwrap();
        legacy["host"]
            .as_object_mut()
            .unwrap()
            .remove("disk_profile");
        *snap = serde_json::from_value(legacy).unwrap();
        assert!(
            dump(&view, &state, 120, 34)
                .unwrap()
                .contains("Disk Profile: Unavailable")
        );
    }
}
