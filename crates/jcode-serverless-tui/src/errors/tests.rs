use super::*;
use jcode_serverless::gateway::ErrorResolution;

#[test]
fn provider_limits_are_external_even_after_work_but_status_alone_is_not_evidence() {
    use Attribution::*;
    for message in [
        "429: The model provider rate limited the request (HTTP 429).",
        "502: hosted turn not replayable: The model provider rate limited the request (HTTP 429).",
        "409: hosted turn not replayable: Rate limited: The usage limit has been reached. Resets in 6h",
        "429 Too Many Requests: turn execution or persistence failed: Anthropic API error (429 Too Many Requests): rate_limit_error",
        "429: Gemini streamGenerateContent failed: Gemini request streamGenerateContent failed (HTTP 429 Too Many Requests): {}",
        "429: selected serverless account has exhausted its usage quota",
        "409: hosted turn not replayable: Anthropic (masked) is unavailable: OAuth usage exhausted",
        "429: usage_limit_reached: The usage limit has been reached",
        "429: insufficient_quota (insufficient_quota): You have no credits",
        "409: The model provider declined the request. Check your provider balance and spending limits.",
        "409: This organization blocks Claude OAuth sign-in.",
        "429: OpenAI-compatible chat request failed endpoint: local model: test auth: key status: 402 Payment Required response: {}",
    ] {
        assert_eq!(Attribution::of(message), External, "{message}");
    }
    for message in [
        "429: tenant rate limit exceeded",
        "429: Too Many Requests",
        "402: serverless session hours exhausted",
        "409: The selected serverless account is cooling down. Check /account for limits.",
        "502: hosted turn outcome unknown: Rate limited: The usage limit has been reached.",
        "409: hosted turn outcome unknown: tool outcome unknown: execution worker disconnected",
        "429: OpenAI-compatible chat request failed endpoint: local model: 429 auth: key status: 400 Bad Request response: status: 429 Too Many Requests",
        "502: transport error quoting usage_limit_reached",
        "unknown reason",
    ] {
        assert_eq!(Attribution::of(message), Unclear, "{message}");
    }
    for message in [
        "500: session history unavailable",
        "409: hosted turn outcome unknown: hosted turn not replayable: tool outcome unknown: missing batch receipts for Bash",
        "502: tool outcome unknown: Rate limited: The usage limit has been reached.",
    ] {
        assert_eq!(Attribution::of(message), Jcode, "{message}");
    }
}

#[test]
fn fault_colors_are_consistent_without_changing_open_state_or_cli_output() {
    for (message, label, fg) in [
        (
            "429: The model provider rate limited the request (HTTP 429).",
            "External",
            GOOD,
        ),
        (
            "502: hosted turn outcome unknown: The device running the model stopped responding.",
            "Unclear",
            WARN,
        ),
        (
            "409: tool outcome unknown: task status unknown (no receipt)",
            "Jcode",
            BAD,
        ),
    ] {
        let mut raw = demo_snapshot();
        raw.session_usage[0].last_error.as_mut().unwrap().message = message.into();
        let event = raw.onboarding[0].events.last_mut().unwrap();
        event.detail = message.into();
        assert_eq!(onboarding::event_color(event), fg);
        assert_eq!(
            session_columns::closed_status_color(Some(&raw.session_usage[0])),
            fg
        );
        let cli = report(&raw, true);
        assert!(cli.contains(&format!("Open       {message}")), "{cli}");
        assert!(!cli.contains('\x1b'));
        for width in [56, 102, 180] {
            let rows = session_lines(&raw, width, 5, 0, true, now_unix_s());
            let cell = rows[1]
                .spans
                .iter()
                .find(|s| s.content.contains(&message[..3]))
                .unwrap();
            assert_eq!(cell.style.fg, Some(fg));
            assert_eq!(rows.last().unwrap().spans[0].style.fg, Some(fg));
        }
        let snap = Snapshot::prepare(raw);
        for width in [32, 48, 60, 102, 180] {
            let mut terminal = Terminal::new(TestBackend::new(width, 3)).unwrap();
            terminal
                .draw(|frame| render(frame, frame.area(), &snap, 0, true))
                .unwrap();
            let buf = terminal.backend().buffer();
            let row = |y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>();
            assert!(row(0).starts_with("24h 1 open · 0 resolved"));
            let text = row(1);
            assert!(text.starts_with("Open"));
            assert_eq!(text.contains(label), width >= 48, "{text}");
            let start = text.find(&message[..3]).unwrap();
            let col = text[..start].chars().count() as u16;
            assert_eq!(buf[(0, 1)].fg, fg);
            assert_eq!(buf[(col, 1)].fg, fg);
            assert_eq!(buf[(col, 1)].bg, SELECTION);
            assert_eq!(buf[(0, 2)].fg, fg);
        }
    }
}

#[test]
fn unreadable_preflight_and_lost_acknowledgement_have_distinct_guidance() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let server = std::thread::spawn(move || {
        for (method, reply) in [("GET", "{}"), ("POST", "{")] {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
            }
            assert!(headers.starts_with(method));
            if method == "POST" {
                let len = headers
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                let mut data = vec![0; len];
                reader.read_exact(&mut data).unwrap();
                assert!(String::from_utf8(data).unwrap().contains("verified note"));
            }
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
    });
    let args = ["--resolve-error", "0123456789ab", "--fix", "verified note"].map(String::from);
    let err = run(&args, &host, Some("fixture"), false).unwrap_err();
    assert!(err.to_string().contains("no update sent"));
    let snapshot = demo_snapshot();
    let row = &snapshot.session_usage[0];
    let err = save(
        &endpoint(&host).unwrap(),
        "fixture",
        &row.tenant_id,
        &row.session_id,
        row.last_error.as_ref().unwrap(),
        Some("verified note"),
    )
    .unwrap_err();
    assert!(err.to_string().contains("check --errors"), "{err:#}");
    server.join().unwrap();
}

#[test]
fn ambiguous_targets_and_missing_note_never_reach_network() {
    for s in [
        "--errors --gateway a --gateway b",
        "--errors --admin-token a --admin-token b",
        "--resolve-error 0123456789ab --fix --logs",
        "--resolve-error 0123456789ab --fix --errors",
        "--resolve-error --demo --fix note",
        "--reopen-error --gateway a",
    ] {
        let args: Vec<String> = s.split_whitespace().map(str::to_owned).collect();
        assert!(parse(&args).is_err(), "{s}");
    }
}

#[test]
fn selection_follows_the_occurrence_across_arrivals_and_hidden_tab_changes() {
    let mut data = demo_snapshot();
    let old = Snapshot::prepare(data.clone());
    let mut row = data.session_usage[0].clone();
    let e = row.last_error.as_mut().unwrap();
    e.occurrence_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
    e.at_unix_s += 100;
    data.session_usage.push(row);
    let new = Snapshot::prepare(data);
    let mut view = View::default();
    view.on_key(KeyCode::Char('!'), KeyModifiers::NONE, &mut false);
    assert!(follow(&old, &new, &mut view.cursor[0]));
    assert!(!follow(&new, &old, &mut 0));
    assert_eq!(view.cursor[0], 1);
    view.on_key(KeyCode::Tab, KeyModifiers::NONE, &mut false);
    view.on_key(KeyCode::Char('!'), KeyModifiers::NONE, &mut false);
    assert_eq!((view.focus, view.tabs[0]), (Panel::Workers, TAB));
    view.cursor[0] = 10;
    view.on_key(KeyCode::Char('e'), KeyModifiers::NONE, &mut false);
    assert_eq!(view.cursor[0], 0);
}

#[test]
fn errors_tab_follows_latest_occurrence_not_last_success_or_row_order() {
    let mut snap = demo_snapshot();
    let now = now_unix_s();
    for (i, message) in [
        "409: turn explicitly cancelled",
        "502: older",
        "502: newest 界",
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = snap.session_usage[0].clone();
        row.session_id = format!("s{i}");
        row.last_error = Some(SessionErrorSnapshot {
            message: message.into(),
            at_unix_s: now - [60, 90000, 3][i],
            occurrence_id: format!("{:032x}", i + 1),
            later_reply: false,
            resolution: (i == 2).then(fixed),
        });
        snap.session_usage.push(row);
    }
    let state = DashboardState {
        snapshot: Some(Snapshot::prepare(snap)),
        gateway_url: "http://127.0.0.1:8788".into(),
        ..Default::default()
    };
    let mut view = View::default();
    view.on_key(KeyCode::Char('!'), KeyModifiers::NONE, &mut false);
    assert_eq!(view.tabs[0], TAB);
    for w in [32, 60, 80, 102, 170] {
        let screen = dump(&view, &state, w, 24).unwrap();
        assert!(screen.contains("Errors"));
        assert!(screen.contains("1 open · 1 resolved"), "{screen}");
        assert!(screen.contains("Resolved"));
        if w >= 80 {
            assert!(screen.find("newest").unwrap() < screen.find("older").unwrap());
            assert!(screen.contains("1 cancelled") && screen.contains("abc1234"));
        }
    }
    let ctrl_s = event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
    let key = |ch| event::KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    assert!(Editor::start(&state, 1).is_err()); // stop
    let mut reopen = Editor::start(&state, 0).unwrap();
    assert!(reopen.prompt(80).contains("reopen"));
    assert!(!reopen.edit(ctrl_s));
    for c in "reopen".chars() {
        assert!(!reopen.edit(key(c)));
    }
    assert!(reopen.edit(ctrl_s));
    let mut resolve = Editor::start(&state, 2).unwrap();
    assert!(resolve.prompt(80).contains("0123456789ab"));
    assert!(!resolve.edit(ctrl_s));
    assert!(!resolve.edit(key('a')));
    assert!(!resolve.edit(event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    assert!(resolve.edit(ctrl_s));
    for _ in 0..53 {
        resolve.edit(key('界'));
    }
    assert!(resolve.prompt(32).ends_with("界▏"));
    resolve.edit(key('x'));
    assert!(resolve.prompt(48).contains("Over 160 bytes"));
    assert!(!resolve.edit(ctrl_s));
    view.on_key(KeyCode::Char('!'), KeyModifiers::NONE, &mut false);
    assert_eq!(view.tabs[0], 0);
}

fn fixed() -> ErrorResolution {
    ErrorResolution {
        at_unix_s: 200,
        fix: "abc1234: verified 界".into(),
    }
}

#[test]
fn sessions_show_the_cause_before_the_hosted_turn_wrappers() {
    let tool =
        "409: hosted turn outcome unknown: hosted turn not replayable: tool outcome unknown:";
    let mut snap = demo_snapshot();
    for (message, compact, full, mark) in [
        (
            format!("{tool} Task: [redacted] Status: unknown (no receipt). The command may have completed. Check the workspace and logs. Do not rerun it automatically."),
            "no ack", "no receipt", '?',
        ),
        (
            format!("{tool} Bash continued on the execution device after its timeout. No final receipt reached this runtime. Check the original device and do not rerun the command."),
            "timeout", "Bash timeout", '?',
        ),
        (
            format!("{tool} execution worker disconnected. A dispatched tool may have run. Do not replay it."),
            "worker", "worker lost", '?',
        ),
        (
            "502: hosted turn outcome unknown: The device running the model stopped responding. Reconnect it and check the conversation and workspace before resending. The request may have run.".into(),
            "device", "device silent", '?',
        ),
        (
            "409: hosted turn not replayable: The model provider rate limited the request (HTTP 429).".into(),
            "limit", "rate limit", '×',
        ),
        (
            "502: hosted turn not replayable: selected serverless account has exhausted its usage quota".into(),
            "limit", "provider limit", '×',
        ),
        (
            "409: hosted turn not replayable: The model provider rejected your API key.".into(),
            "login", "login rejected", '×',
        ),
        (
            "409: hosted turn not replayable: This turn lost access to the model on your device.".into(),
            "model", "model unbound", '×',
        ),
    ] {
        let e = snap.session_usage[0].last_error.as_mut().unwrap();
        e.message = message.clone();
        e.at_unix_s = 100;
        for width in [56, 100, 200, 360] {
            let rows = session_lines(&snap, width, 5, 0, true, 225);
            assert!(rows.iter().all(|r| r.width() <= width));
            let row = rows[1].to_string();
            let preview = row.rsplit_once(&message[..3]).unwrap().1.trim_end();
            assert!(!preview.contains("hosted") && !preview.contains('…'), "{row}");
            if width == 360 {
                assert!(preview.contains(full) && preview.contains("no replay"), "{row}");
                assert_eq!(preview.contains("unknown"), mark == '?', "{row}");
                assert!(rows.last().unwrap().to_string().contains(&message));
            } else {
                assert!(preview.contains(mark), "{row}");
                if width == 100 {
                    assert!(preview.contains(compact), "{row}");
                }
            }
        }
        assert!(report(&snap, true).contains(&message));
    }
}

#[test]
fn earlier_error_with_a_later_reply_remains_open_and_retains_the_replay_warning() {
    let mut raw = demo_snapshot();
    let row = &mut raw.session_usage[0];
    let e = row.last_error.as_mut().unwrap();
    e.at_unix_s = 100;
    e.message = "409: hosted turn not replayable: The model provider rejected your API key.".into();
    e.later_reply = true;
    assert_eq!(State::of(e), State::Open);
    let compact = cell(e, 225, 16);
    assert!(
        compact.starts_with("~2m 409:") && compact.ends_with('×'),
        "{compact}"
    );
    assert!(cell(e, 225, 64).starts_with("Earlier 2m 409:"));
    let selected = detail(e, 225, 120).to_string();
    assert!(selected.contains("Open") && selected.contains("later reply"));
    assert_eq!(session_columns::closed_status_color(Some(row)), MUTED);
    assert!(report(&raw, true).contains("later reply recorded"));
}

const MAX_COST: &str = "OpenRouter cannot reserve the maximum cost of this request with the available credits. Shorten the prompt, lower JCODE_OPENROUTER_MAX_TOKENS, or choose a lower-cost model with /model.";
const OUTPUT_RESERVATION: &str = "OpenRouter rejected the output reservation. Lower JCODE_OPENROUTER_MAX_TOKENS, check your provider credits, or choose a lower-cost model with /model.";
const LOGIN_RENEWAL: &str = "Jcode could not refresh the selected serverless login. Check /login or choose another account with /model.";
const OPENAI_EOF: &str = "OpenAI HTTPS stream ended before message completion marker";

#[test]
fn activity_distinguishes_model_loss_and_request_hints_without_assigning_blame() {
    let unknown = "502: hosted turn outcome unknown:";
    let review = "The request may have run. Check the conversation and workspace before continuing. Do not repeat the request automatically.";
    let mut snap = demo_snapshot();
    for (message, narrow, compact, full) in [
        (
            format!("{unknown} The connection to the device running the model closed before a final reply arrived. Reconnect that device. {review}"),
            "LK?", "link?", "model link · unknown/no replay",
        ),
        (
            format!("{unknown} The device running the model did not reply in time (reply deadline expired). Reconnect that device. {review}"),
            "TO?", "timeout?", "model timeout · unknown/no replay",
        ),
        (
            format!("{unknown} The model worker reported an error after the request was sent. {review}"),
            "TX?", "sent?", "post-dispatch · unknown/no replay",
        ),
        (
            format!("409: {MAX_COST}"),
            "cost", "max cost", "OpenRouter max cost · trim input",
        ),
        (
            format!("409: {OUTPUT_RESERVATION}"),
            "out", "reserve", "OpenRouter · lower output tokens",
        ),
        (
            format!("409: {LOGIN_RENEWAL}"),
            "auth", "renewal", "login refresh · /login",
        ),
        (
            format!("502: hosted turn not replayable: {OPENAI_EOF}"),
            "EOF×", "EOF×", "OpenAI EOF · review · no replay",
        ),
        (
            "409: The selected serverless account is cooling down. Check /account for limits and reset times, or choose another login with /model.".into(),
            "cool", "cooldown", "account cooldown · /account",
        ),
        (
            "400: The model provider returned HTTP 404. Check the configured base URL on the device running the model. Run /refresh-model-list and select the exact model ID with /model.".into(),
            "P404", "prov 404", "provider 404 · check URL/model",
        ),
        (
            "400: The model provider could not find the endpoint or model (HTTP 404). Check the API base URL and version (usually /v1) on the device running the model. Run /refresh-model-list and select the exact model ID with /model.".into(),
            "P404", "prov 404", "provider 404 · check URL/model",
        ),
        (
            "400: The model does not exist or this login cannot use it. Run /refresh-model-list and choose an available model with /model.".into(),
            "ID", "model ID", "model ID · check access",
        ),
        (
            "400: This model isn't available on your ChatGPT account. Use /model to choose an available model, then resend.".into(),
            "plan", "GPT plan", "ChatGPT plan · /model",
        ),
        (
            "400: This model isn't available on your ChatGPT account. Run /refresh-model-list on the signed-in device, then use /model to choose a model listed for that login.".into(),
            "plan", "GPT plan", "ChatGPT plan · /model",
        ),
        (
            "400: The model provider rejected the request (HTTP 404). Check that the model accepts the supplied input and parameters.".into(),
            "P404", "prov 404", "provider 404 · check URL/model",
        ),
        (
            "400: The model provider rejected the request (HTTP 400). Check that the model accepts the supplied input and parameters.".into(),
            "P400", "prov 400", "provider 400 · check model/input",
        ),
    ] {
        let e = snap.session_usage[0].last_error.as_mut().unwrap();
        e.message = message.clone();
        e.at_unix_s = 100;
        assert_eq!(badge(e), ("Open · Unclear", WARN), "{message}");
        for (width, label) in [(56, narrow), (100, compact), (360, full)] {
            let rows = session_lines(&snap, width, 5, 0, true, 225);
            let row = rows[1].to_string();
            let preview = row.rsplit_once(&message[..4]).unwrap().1.trim();
            assert_eq!(preview, label, "{row}");
            if width == 360 {
                assert!(rows.last().unwrap().to_string().contains(&message));
            }
        }
        assert!(report(&snap, true).contains(&message));
    }
}

#[test]
fn cost_renewal_and_eof_hints_require_exact_gateway_messages_and_keep_stops() {
    let stop = "hosted turn not replayable:";
    let mut e = SessionErrorSnapshot {
        at_unix_s: 100,
        occurrence_id: "0123456789abcdef0123456789abcdef".into(),
        ..Default::default()
    };
    for (code, cause, compact, full) in [
        ("409", MAX_COST, "cost×", "OpenRouter max cost"),
        ("409", OUTPUT_RESERVATION, "reserve×", "output reservation"),
        ("409", LOGIN_RENEWAL, "renewal×", "login refresh"),
        ("502", OPENAI_EOF, "EOF×", "OpenAI EOF · review"),
    ] {
        e.message = format!("{code}: {stop} {cause}");
        assert!(cell(&e, 225, 16).ends_with(compact));
        assert_eq!(
            cell(&e, 225, 46),
            format!("Open 2m {code}: {full} · no replay")
        );
        for message in [
            format!("{code}: quoting {cause}"),
            format!("{code} quoted: {cause}"),
            format!("{code}: {cause} private detail"),
            format!("400: {cause}"),
        ] {
            let (fault, preview) = Attribution::classify(&message);
            assert_eq!(fault, Attribution::Unclear, "{message}");
            assert!(preview.is_none(), "{message}");
        }
        e.message = format!("{code}: {stop} {cause} private detail");
        assert_eq!(cell(&e, 225, 46), format!("Open 2m {code}: no replay"));
        e.message = format!("{code}: hosted turn outcome unknown: {stop} {cause}");
        assert!(cell(&e, 225, 16).ends_with("turn?"));
    }
    assert!(
        Attribution::classify(&format!("502: {OPENAI_EOF}"))
            .1
            .is_none()
    );
    e.message = format!(
        "502 Bad Gateway: turn execution or persistence failed: {stop} inference already performed work: {OPENAI_EOF}"
    );
    assert!(cell(&e, 225, 12).ends_with("EOF×"));
}

#[test]
fn plain_previews_require_the_exact_diagnosis_and_never_replace_a_stop() {
    let rejected = "The model provider rejected the request (HTTP 404). Check that the model accepts the supplied input and parameters.";
    let cooldown = "The selected serverless account is cooling down. Check /account for limits and reset times, or choose another login with /model.";
    let dispatched = "The model worker reported an error after the request was sent.";
    for message in [
        format!("409: {rejected}"),
        format!("400: {cooldown}"),
        format!("400: quoting {rejected}"),
        format!("409: {cooldown} private detail"),
        format!("502: {dispatched}"),
    ] {
        assert!(Attribution::classify(&message).1.is_none(), "{message}");
    }
    let mut e = SessionErrorSnapshot {
        at_unix_s: 100,
        resolution: Some(fixed()),
        ..Default::default()
    };
    for (code, cause) in [("400", rejected), ("409", cooldown)] {
        e.message = format!("{code}: hosted turn not replayable: {cause}");
        assert_eq!(cell(&e, 225, 46), format!("Resolved 2m {code}: no replay"));
        e.message = format!("{code}: hosted turn outcome unknown: {cause}");
        assert_eq!(
            cell(&e, 225, 46),
            format!("Resolved 2m {code}: turn result? no replay")
        );
    }
    e.message = format!("502: quoting hosted turn outcome unknown: {dispatched}");
    assert!(cell(&e, 225, 16).ends_with("turn?"));
    e.message = format!(
        "502: turn execution or persistence failed: hosted turn outcome unknown: {dispatched}"
    );
    assert_eq!(cell(&e, 225, 16), "✓2m 502: sent?");
}

#[test]
fn preview_never_turns_uncertain_work_into_a_provider_rejection() {
    let mut error = SessionErrorSnapshot {
        at_unix_s: 100,
        resolution: Some(fixed()),
        ..Default::default()
    };
    for marker in ["hosted turn outcome unknown:", "tool outcome unknown:"] {
        error.message = format!("429: {marker} Rate limited: private detail");
        let text = cell(&error, 225, 16);
        assert!(
            text.starts_with("✓2m 429:") && text.ends_with('?'),
            "{text}"
        );
        assert!(!text.contains("limit") && !text.contains("private"));
    }
    error.message = "429: hosted turn not replayable: private detail".into();
    assert_eq!(cell(&error, 225, 46), "Resolved 2m 429: no replay");
    error.message = "429: tenant rate limit exceeded".into();
    assert_eq!(
        cell(&error, 225, 46),
        "Resolved 2m ago 429: tenant rate limit exceeded"
    );
}

#[test]
fn fixes_and_recurrence_render_in_the_same_narrow_column() {
    use unicode_width::UnicodeWidthStr;
    let mut snap = demo_snapshot();
    for (id, resolution, symbol, label, fg) in [
        ("0123456789abcdef0123456789abcdef", None, "!", "Open", BAD),
        (
            "0123456789abcdef0123456789abcdef",
            Some(fixed()),
            "✓",
            "Resolved",
            GOOD,
        ),
        ("fedcba9876543210fedcba9876543210", None, "!", "Open", BAD),
        ("", None, "?", "Untracked", WARN),
    ] {
        let e = snap.session_usage[0].last_error.as_mut().unwrap();
        e.occurrence_id = id.into();
        e.resolution = resolution;
        e.at_unix_s = 100;
        for width in [56, 78, 90, 100, 106, 120, 135, 180, 360] {
            let rows = session_lines(&snap, width, 5, 0, true, 225);
            assert!(rows.iter().all(|r| r.width() <= width));
            let error = rows[1]
                .spans
                .iter()
                .find(|s| s.content.contains("409"))
                .unwrap_or_else(|| panic!("{width}: {}", rows[1]));
            assert_eq!(error.style.fg, Some(fg));
            assert!(error.content.starts_with(symbol) || error.content.starts_with(label));
            let header = rows[0].to_string();
            let row = rows[1].to_string();
            assert_eq!(
                header.split_once("LAST ERROR").unwrap().0.width(),
                row.split_once(error.content.as_ref()).unwrap().0.width()
            );
            let selected = rows.last().unwrap().to_string();
            assert!(selected.starts_with(label), "{selected}");
            assert_eq!(selected.contains("abc1234"), fg == GOOD);
            if width >= 100 && fg == GOOD {
                assert!(
                    selected.contains("Resolved 25s ago") && selected.contains("2m ago: 409:"),
                    "{selected}"
                );
            }
        }
        if fg == GOOD {
            assert_eq!(
                session_columns::closed_status_color(Some(&snap.session_usage[0])),
                MUTED
            );
        }
    }
}

#[test]
fn report_includes_no_prompts_and_distinguishes_stop_from_unknown_work() {
    let mut snap = demo_snapshot();
    let mut row = snap.session_usage[0].clone();
    row.last_error.as_mut().unwrap().resolution = Some(fixed());
    snap.session_usage.push(row.clone());
    row.last_error.as_mut().unwrap().message = "409: turn explicitly cancelled".into();
    row.last_error.as_mut().unwrap().resolution = None;
    snap.session_usage.push(row.clone());
    row.last_error.as_mut().unwrap().message =
        "409: tool outcome unknown: turn explicitly cancelled\n\x1b".into();
    snap.session_usage.push(row);
    let full = report(&snap, false);
    assert!(full.contains("Resolved") && full.contains("abc1234") && full.contains("Cancelled"));
    let open = report(&snap, true);
    assert!(open.contains("Open") && open.contains("tool outcome unknown"));
    assert_eq!(open.lines().count(), 3);
    for needle in [
        "Run the tests",
        "jeremy",
        "abc1234",
        "Resolved",
        "Cancelled",
        "\x1b",
    ] {
        assert!(!open.contains(needle));
    }
}

#[test]
fn require_unique_current_ids_and_never_write_in_demo_or_mixed_modes() {
    let mut snap = demo_snapshot();
    assert!(select(&snap, "0123456789ab").is_ok());
    for id in ["", "0", "0123456789az", "ffffffffffff"] {
        assert!(select(&snap, id).is_err());
    }
    snap.session_usage.push(snap.session_usage[0].clone());
    assert!(select(&snap, "0123456789ab").is_err());
    for args in [
        "--demo --resolve-error 0123456789ab --fix verified",
        "--reopen-error 0123456789ab --demo",
        "--dump --errors",
        "--errors --logs",
        "--resolve-error f",
        "--fix verified",
        "--resolve-error 0123456789ab --fix verified --reopen-error f",
    ] {
        let args: Vec<String> = args.split_whitespace().map(str::to_string).collect();
        assert!(requested(&args));
        assert!(run(&args, "127.0.0.1:1", None, true).is_err());
    }
    assert!(endpoint("http://gateway.invalid").is_err());
    assert!(endpoint("https://gateway.invalid").is_ok());
    assert!(endpoint("127.0.0.1:8788").is_ok());
}
