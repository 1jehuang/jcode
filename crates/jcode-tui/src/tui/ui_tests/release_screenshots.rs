//! Renders one real TUI frame per release "Visual & UI" bullet and dumps it as
//! `client:cells` JSON for `cargo run --locked -p jcode-compose -- --cells`.
//! Run: scripts/render_release_screenshots.sh <out-dir>
use super::*;
use ratatui::style::{Color, Modifier};

const W: u16 = 104;
const H: u16 = 30;

fn rgb(color: Color) -> serde_json::Value {
    let (r, g, b) = match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Reset => return serde_json::Value::Null,
        Color::Black => (0, 0, 0),
        Color::Red => (205, 49, 49),
        Color::Green => (13, 188, 121),
        Color::Yellow => (229, 229, 16),
        Color::Blue => (36, 114, 200),
        Color::Magenta => (188, 63, 188),
        Color::Cyan => (17, 168, 205),
        Color::Gray => (180, 180, 180),
        Color::DarkGray => (102, 102, 102),
        Color::LightRed => (241, 76, 76),
        Color::LightGreen => (35, 209, 139),
        Color::LightYellow => (245, 245, 67),
        Color::LightBlue => (59, 142, 234),
        Color::LightMagenta => (214, 112, 214),
        Color::LightCyan => (41, 184, 219),
        Color::White => (229, 229, 229),
        Color::Indexed(i) => xterm_256(i),
    };
    serde_json::json!([r, g, b])
}

fn xterm_256(i: u8) -> (u8, u8, u8) {
    const BASE: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 49, 49),
        (13, 188, 121),
        (229, 229, 16),
        (36, 114, 200),
        (188, 63, 188),
        (17, 168, 205),
        (229, 229, 229),
        (102, 102, 102),
        (241, 76, 76),
        (35, 209, 139),
        (245, 245, 67),
        (59, 142, 234),
        (214, 112, 214),
        (41, 184, 219),
        (255, 255, 255),
    ];
    match i {
        0..=15 => BASE[i as usize],
        16..=231 => {
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            let n = i - 16;
            (level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            (v, v, v)
        }
    }
}

fn dump(name: &str, app: &TestState) {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(W, H)).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
    let buf = terminal.backend().buffer();
    let text_row = |y: u16| {
        (0..W)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect::<String>()
    };
    let start = (0..H).find(|&y| text_row(y).contains("1›")).unwrap_or(0);
    let end = (0..H)
        .rev()
        .find(|&y| !text_row(y).trim().is_empty())
        .unwrap_or(H - 1)
        + 1;
    let mut rows = Vec::new();
    for y in start..end {
        let mut row = Vec::new();
        let mut skip = 0usize;
        for x in 0..W {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let cell = &buf[(x, y)];
            let sym = cell.symbol().to_string();
            skip = unicode_width::UnicodeWidthStr::width(sym.as_str()).saturating_sub(1);
            let m = cell.modifier;
            let flags = u8::from(m.contains(Modifier::BOLD))
                | (u8::from(m.contains(Modifier::ITALIC)) << 1)
                | (u8::from(m.contains(Modifier::DIM)) << 2)
                | (u8::from(m.contains(Modifier::REVERSED)) << 4);
            row.push(serde_json::json!([sym, rgb(cell.fg), rgb(cell.bg), flags]));
        }
        rows.push(row);
    }
    let json = serde_json::json!({"width": W, "height": end - start, "rows": rows});
    // Printed rather than written so it also works when tests run on a remote builder.
    println!("RELEASE_SHOT {name} {json}");
}

fn convo(extra: Vec<DisplayMessage>) -> Vec<DisplayMessage> {
    let mut msgs = vec![
        DisplayMessage::user("refactor the session picker and run the tests"),
        DisplayMessage::assistant(
            "On it. I'll split the picker state out first, then run the suite.",
        ),
    ];
    msgs.extend(extra);
    msgs
}

#[test]
#[ignore]
fn release_screenshots() {
    dump(
        "context-notice-token-cost",
        &TestState {
            display_messages: convo(vec![
                DisplayMessage::system("Loaded project memory · ~120 tok")
                    .with_title("Context notification"),
                DisplayMessage::system("Skill `release` loaded · ~1.1k tok")
                    .with_title("Context notification"),
                DisplayMessage::system(
                    "573 new MCP tools available via mcp (agentcard) · ~18.4k tok",
                )
                .with_title("Context notification"),
            ]),
            ..Default::default()
        },
    );
    dump(
        "queued-followups-beside-prompt",
        &TestState {
            display_messages: convo(vec![]),
            input: "also update the docs".into(),
            cursor_pos: 20,
            queued_messages: vec!["bump the changelog".into(), "then open a PR".into()],
            ..Default::default()
        },
    );
    dump(
        "swarm-await-still-working",
        &TestState {
            display_messages: convo(
                [
                    "🐝 **Swarm await finished**\n\nTimed out. Still waiting on: fox (busy)\n\nMember statuses:\n  ✓ owl (ready)\n  ✗ fox (busy)",
                    "🐝 **Swarm await finished**\n\nTimed out.\n\nMember statuses:\n  ✓ owl (ready)\n  ✗ heron (stopped)",
                ]
                .into_iter()
                .map(|content| {
                    let mut m = DisplayMessage::system(content);
                    m.role = "background_task".into();
                    m
                })
                .collect(),
            ),
            ..Default::default()
        },
    );
    dump(
        "auto-poke-skip-and-countdown",
        &TestState {
            display_messages: convo(vec![
                DisplayMessage::system(crate::todo::followup::incomplete_poke_notice(3)),
                DisplayMessage::assistant(
                    "Picker split is done. Two tests still fail, looking now.",
                ),
                DisplayMessage::system("Auto-poke skipped: a follow-up is already queued."),
            ]),
            ..Default::default()
        },
    );
    crate::tui::ui::header::set_test_logins(&[
        ("claude", "work", "jeremy@example.com"),
        ("openai", "personal", "jeremy.h@example.com"),
    ]);
    let usage = |label: &str, email: &str, five: f32, week: f32, exhausted: bool| {
        crate::protocol::AccountUsageSnapshot {
            label: label.into(),
            email: Some(email.into()),
            exhausted,
            extra_usage_enabled: false,
            primary_label: Some("5-hour".into()),
            five_hour_ratio: Some(five),
            secondary_label: Some("7-day".into()),
            five_hour_resets_at: None,
            seven_day_resets_at: None,
            seven_day_ratio: Some(week),
            additional_windows: Vec::new(),
            resets_at: None,
            error: None,
            banked_resets: None,
            banked_expires_at: None,
            banked_next_at: None,
        }
    };
    crate::usage::set_remote_account_usage(
        vec![usage("work", "jeremy@example.com", 1.0, 0.64, true)],
        vec![usage("personal", "jeremy.h@example.com", 0.22, 0.31, false)],
    );
    let auth = crate::auth::AuthStatus {
        anthropic: crate::auth::ProviderAuth {
            state: crate::auth::AuthState::Available,
            has_oauth: true,
            oauth_state: crate::auth::AuthState::Available,
            has_api_key: false,
        },
        openai: crate::auth::AuthState::Available,
        openai_has_oauth: true,
        openai_oauth_state: crate::auth::AuthState::Available,
        ..Default::default()
    };
    dump(
        "account-router-inline",
        &TestState {
            display_messages: convo(vec![{
                let mut m = DisplayMessage::error(
                    "Error: 429 rate limit: usage limit reached for this account. Run /fix to attempt recovery.",
                );
                m.title = Some("Account router".into());
                m
            }]),
            auth: Some(auth),
            ..Default::default()
        },
    );
}
