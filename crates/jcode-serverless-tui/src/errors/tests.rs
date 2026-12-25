use super::*;
use jcode_serverless::gateway::ErrorResolution;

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
        row,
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
