//! `jcode-serverless-tui`: Terminal operator dashboard for the Jcode Serverless Runtime.
//!
//! Mirrors `jr-ops-tui` and `jcode-telemetry-dashboard` in layout, keybindings,
//! rounded panels, tabbed titles, and `jcode-tui-style` palette.
#![deny(unsafe_code)]

mod billing;
mod cost;
mod idle;
mod onboarding;
use onboarding::onboarding_lines;
mod runtime;
mod session_columns;
mod transcript;
#[cfg(test)]
use session_columns::session_lines;
mod history;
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
  jcode-serverless-tui --logs [-f]      print gateway logs via the admin API (no AWS login)
  jcode-serverless-tui --demo            run with realistic demo telemetry
  jcode-serverless-tui --dump [WxH]      print one frame as plain text and exit (default 120x34)

Keys: tab panel · left/right tab · up/down row · enter view session · z zoom · u accounts · e environments · r refresh · q quit

The admin token is only sent to https:// gateways or loopback addresses;
plaintext HTTP to remote hosts is refused.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Workers,
    Runtime,
}

impl Panel {
    pub const ALL: [Self; 2] = [Self::Workers, Self::Runtime];

    pub fn tabs(self) -> &'static [&'static str] {
        match self {
            Self::Workers => &[
                "Sessions",
                "Clients",
                "Workers",
                "Tenants",
                "Accounts",
                "Environments",
                "History",
            ],
            Self::Runtime => &[
                "AWS Host",
                "Vault",
                "Auth Proxy",
                "Endpoints",
                "Cost",
                "Onboarding",
            ],
        }
    }
}

pub struct View {
    pub focus: Panel,
    pub tabs: [usize; Panel::ALL.len()],
    pub cursor: [usize; Panel::ALL.len()],
    pub zoom: bool,
}

impl Default for View {
    fn default() -> Self {
        Self {
            focus: Panel::Workers,
            tabs: [0; Panel::ALL.len()],
            cursor: [0; Panel::ALL.len()],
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
            KeyCode::Char('u') => {
                self.focus = Panel::Workers;
                self.tabs[0] = if self.tabs[0] == 4 { 0 } else { 4 };
            }
            KeyCode::Char('e') => {
                self.focus = Panel::Workers;
                self.tabs[0] = if self.tabs[0] == 5 { 0 } else { 5 };
            }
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
        .filter_map(|key| match jcode_env::var(key) {
            Ok(region) => Some(region),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => {
                eprintln!("Ignoring non-Unicode {key} region override");
                None
            }
        })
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
    billing: billing::Report,
    pub aws_host: Option<AwsHostStatus>,
    pub last_error: Option<String>,
    /// One-shot message (e.g. a failed session view), cleared on the next key.
    pub notice: Option<String>,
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
        version: "012345abc".to_string(),
        runtime_semver: Some("1.2.2".into()),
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
                idle_since_unix_s: None,
            },
            WorkerSnapshot {
                tenant_id: "jeremy".to_string(),
                session_id: "sess_justrust".to_string(),
                workdir: Some("/home/jeremy/justrust".to_string()),
                connected_at_unix_s: now.saturating_sub(910),
                idle_since_unix_s: Some(now.saturating_sub(48)),
            },
            WorkerSnapshot {
                tenant_id: "team-ci".to_string(),
                session_id: "sess_pr_2441".to_string(),
                workdir: Some("/home/runner/work/jcode".to_string()),
                connected_at_unix_s: now.saturating_sub(145),
                idle_since_unix_s: Some(now.saturating_sub(110)),
            },
        ],
        tenant_hardware: None,
        tenant_entitlements: vec![jcode_serverless::gateway::TenantEntitlementSnapshot {
            email: None,
            tenant_id: "jeremy".into(),
            account_created_at_unix_s: Some(now.saturating_sub(84 * 86400)),
            remaining_seconds: Some(153000),
            limit_seconds: Some(180000),
            plan: Some("Demo plan".into()),
        }],
        onboarding: vec![jcode_serverless::gateway::TenantOnboardingSnapshot {
            tenant_id: "jeremy".into(),
            state: "stuck".into(),
            tracked_since_unix_s: Some(now.saturating_sub(600)),
            first_completed_turn_unix_s: None,
            onboarding_sessions: vec!["sess_previous".into()],
            regular_sessions: Vec::new(),
            completed_sessions: 0,
            submitted_sessions: 1,
            reconstructed: false,
            events: vec![
                jcode_serverless::gateway::OnboardingEvent {
                    at_unix_s: now.saturating_sub(600),
                    kind: "grant".into(),
                    session_id: None,
                    detail: "login · anthropic · uploaded 0 · vault has []".into(),
                },
                jcode_serverless::gateway::OnboardingEvent {
                    at_unix_s: now.saturating_sub(125),
                    kind: "failed".into(),
                    session_id: Some("sess_previous".into()),
                    detail: "409 Conflict: selected account is not in the uploaded vault".into(),
                },
            ],
        }],
        session_usage: vec![jcode_serverless::gateway::SessionUsageSnapshot {
            tenant_id: "jeremy".into(),
            session_id: "sess_jcode_main".into(),
            provider: Some("anthropic".into()),
            model: Some("sonnet".into()),
            tokens: Some(12840),
            input_tokens: Some(12000),
            output_tokens: Some(840),
            api_cost_usd: Some(0.083),
            prompt_count: Some(3),
            last_prompt: Some("Run the tests".into()),
            last_error: Some(jcode_serverless::gateway::SessionErrorSnapshot {
                message: "409: selected serverless account is not in the uploaded vault".into(),
                at_unix_s: now.saturating_sub(125),
            }),
            client_version: Some("1.5.0-dev".into()),
            client_os: Some("linux".into()),
            execution_env: Some("demo-runner".into()),
            execution_env_local: Some(false),
            stable_version_at_use: Some("1.2.1".into()),
            runtime_version: Some("v1.2.1".into()),
            plan_title: Some("Test suite".into()),
        }],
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

/// The operator token grants access to every tenant's status, so never send it
/// over plaintext HTTP to a remote host. Loopback is exempt so local gateways
/// and `--gateway 127.0.0.1:8788` keep working without TLS.
fn ensure_admin_token_transport(gateway_url: &str) -> Result<()> {
    if gateway_url.starts_with("https://") {
        return Ok(());
    }
    let rest = gateway_url.strip_prefix("http://").unwrap_or(gateway_url);
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = match host_port.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(v6),
        None => host_port.split(':').next().unwrap_or(host_port),
    };
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if loopback {
        Ok(())
    } else {
        anyhow::bail!(
            "refusing to send the admin token over plaintext HTTP to {host}; use https:// or a loopback gateway"
        )
    }
}

pub fn fetch_status(gateway_url: &str, admin_token: Option<&str>) -> Result<GatewayStatusSnapshot> {
    let body = admin_get(gateway_url, admin_token, "/v1/admin/status", 2)?;
    Ok(serde_json::from_slice(&body)?)
}

/// GET an admin endpoint over https (via curl) or plain http (local gateway).
pub fn admin_get(
    gateway_url: &str,
    admin_token: Option<&str>,
    path: &str,
    timeout_s: u64,
) -> Result<Vec<u8>> {
    if admin_token.is_some() {
        ensure_admin_token_transport(gateway_url)?;
    }
    if gateway_url.starts_with("https://") {
        let url = format!("{}{path}", gateway_url.trim_end_matches('/'));
        let mut cmd = jcode_env::command("curl");
        cmd.args([
            "-sksS",
            "--fail-with-body",
            "--max-time",
            &timeout_s.to_string(),
        ]);
        if let Some(tok) = admin_token {
            cmd.args([
                "-H",
                &format!("{}: {tok}", jcode_serverless::gateway::ADMIN_TOKEN_HEADER),
            ]);
        }
        cmd.arg(&url);
        let out = cmd.output()?;
        if !out.status.success() {
            let mut err = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if err.is_empty() {
                err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            }
            anyhow::bail!(
                "{}",
                if err.is_empty() {
                    "https request failed".to_string()
                } else {
                    err
                }
            );
        }
        return Ok(out.stdout);
    }

    let addr = gateway_url
        .strip_prefix("http://")
        .unwrap_or(gateway_url)
        .trim_end_matches('/');
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(timeout_s)))?;
    stream.set_write_timeout(Some(Duration::from_secs(timeout_s)))?;
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n");
    if let Some(tok) = admin_token {
        req.push_str(&format!(
            "{}: {tok}\r\n",
            jcode_serverless::gateway::ADMIN_TOKEN_HEADER
        ));
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body = raw[split + 4..].to_vec();
    if !head.starts_with("HTTP/1.1 200") {
        let status = head.lines().next().unwrap_or("error");
        let detail = String::from_utf8_lossy(&body);
        anyhow::bail!("gateway returned {status} {}", detail.trim());
    }
    Ok(body)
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
        if let Some(version) = snap
            .runtime_semver
            .as_deref()
            .and_then(session_columns::semver_label)
            .or_else(|| session_columns::semver_label(&snap.version))
        {
            row1.push(s("  ·  Runtime ", FAINT));
            row1.push(bold(format!("v{version}"), ACCENT));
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
    if let Some(note) = &state.notice {
        row2.push(s(note.clone(), WARN));
    } else if let Some(snap) = &state.snapshot {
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

    if tab == 6 {
        history::render(frame, inner, snap, cursor, focused);
        return;
    }
    if matches!(tab, 0 | 4 | 5) {
        use session_columns::SessionPage;
        let page = match tab {
            4 => SessionPage::Accounts,
            5 => SessionPage::Environments,
            _ => SessionPage::Activity,
        };
        lines = session_columns::render_session_rows(
            snap,
            w,
            inner.height.saturating_sub(1) as usize,
            cursor,
            focused,
            now_unix_s(),
            page,
            state.aws_host.as_ref(),
        );
    } else if tab == 1 {
        lines.push(fit_line(
            vec![bold(
                "STATUS  KIND         TENANT EMAIL             AGE     SESSION          TARGET",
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
                    format!(" {:<12}", clip_str(&client.kind, 12)),
                    INPUT_TINT,
                ));
                let age = tenant_age(snap, &client.tenant_id);
                let age_fg = session_columns::age_color(&age);
                row.push(s(format!(" {:<24}", clip_str(tenant_label, 24)), age_fg));
                row.push(s(format!(" {:<7}", age), age_fg));
                row.push(s(
                    format!(" {:<16} ", clip_str(&client.session_id, 16)),
                    ACCENT,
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
                "STATUS  TENANT EMAIL             AGE     SESSION          WORKDIR",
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
                let age = tenant_age(snap, &worker.tenant_id);
                let age_fg = session_columns::age_color(&age);
                row.push(s(format!(" {:<24}", clip_str(tenant_label, 24)), age_fg));
                row.push(s(format!(" {:<7}", age), age_fg));
                row.push(s(
                    format!(" {:<16} ", clip_str(&worker.session_id, 16)),
                    ACCENT,
                ));
                row.push(match &worker.workdir {
                    Some(dir) => s(dir, HEADER),
                    None => s("-", MUTED),
                });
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
                        "TENANT EMAIL                         AGE     STORED PROVIDERS",
                        HEADER,
                    )],
                    w,
                ));
                for entry in snap.vault.iter().take(8) {
                    let label = tenant_email(snap, &entry.tenant_id);
                    let age = tenant_age(snap, &entry.tenant_id);
                    let age_fg = session_columns::age_color(&age);
                    let mut spans = vec![s(format!("{:<36} ", clip_str(label, 36)), age_fg)];
                    spans.push(s(format!("{:<7} ", age), age_fg));
                    for (i, provider) in entry.providers.iter().enumerate() {
                        if i > 0 {
                            spans.push(s(", ", MUTED));
                        }
                        spans.push(bold(provider, provider_color(provider)));
                    }
                    lines.push(fit_line(spans, w));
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
    } else if tab == 5 {
        if let Some(snap) = &state.snapshot {
            lines.extend(onboarding_lines(snap, now_unix_s(), w));
        } else {
            lines.push(fit_line(vec![s("Disconnected from gateway.", MUTED)], w));
        }
    } else if tab == 4 {
        lines.extend(state.billing.lines(w));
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
            bold("u", HEADER),
            s(" accounts · ", MUTED),
            bold("e", HEADER),
            s(" env · ", MUTED),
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

fn tenant_age(snapshot: &GatewayStatusSnapshot, tenant: &str) -> String {
    let created = snapshot
        .tenant_entitlements
        .iter()
        .find(|e| e.tenant_id == tenant)
        .and_then(|e| e.account_created_at_unix_s);
    session_columns::account_age(now_unix_s(), created)
}

fn tenant_email<'a>(snapshot: &'a GatewayStatusSnapshot, tenant_id: &str) -> &'a str {
    snapshot
        .vault
        .iter()
        .find(|entry| entry.tenant_id == tenant_id)
        .and_then(|entry| entry.email.as_deref())
        .map(str::trim)
        .filter(|email| !email.is_empty())
        // Tenants without vault credentials still have a login email on disk.
        .or_else(|| {
            snapshot
                .tenant_entitlements
                .iter()
                .find(|e| e.tenant_id == tenant_id)
                .and_then(|e| e.email.as_deref())
                .map(str::trim)
                .filter(|email| !email.is_empty())
        })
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
            Panel::Runtime => render_runtime(frame, root[1], view, state),
        }
    } else {
        // The AWS Host tab has at most 8 body lines, so give the spare rows to Sessions.
        let runtime = if view.tabs[Panel::Runtime as usize] == 0 {
            Constraint::Length(10.min(root[1].height * 2 / 5))
        } else {
            Constraint::Percentage(40)
        };
        let body = Layout::vertical([Constraint::Min(0), runtime]).split(root[1]);
        render_workers(frame, body[0], view, state);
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
#[path = "dashboard_tests.rs"]
mod tests;
