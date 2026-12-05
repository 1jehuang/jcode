use super::*;
use ratatui::backend::TestBackend;

fn shell(script: &str) -> Vec<String> {
    if cfg!(windows) {
        vec!["cmd".into(), "/C".into(), script.into()]
    } else {
        vec!["sh".into(), "-c".into(), script.into()]
    }
}

fn settings(argv: Vec<String>, timeout_ms: u64) -> StatusLineSettings {
    StatusLineSettings {
        argv,
        timeout: Duration::from_millis(timeout_ms),
        max_rows: 2,
        refresh: None,
    }
}

fn trigger(session: &str) -> StatusLineTrigger {
    StatusLineTrigger {
        session_id: Some(session.to_string()),
        ..Default::default()
    }
}

fn text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn sgr_colors_become_styles_and_other_escapes_are_dropped() {
    let line = ansi_line(
        "\u{1b}[32mlive\u{1b}[0m \u{1b}[38;5;222;48;2;66;50;18mcut\u{1b}[0m\t\u{1b}]0;title\u{7}x\u{1b}[2Ky\u{8}",
    );
    assert_eq!(text(&line), "live cut xy");
    assert_eq!(line.spans[0].style.fg, Some(Color::Indexed(2)));
    assert_eq!(line.spans[1].style, Style::default());
    assert_eq!(line.spans[2].style.fg, Some(Color::Indexed(222)));
    assert_eq!(line.spans[2].style.bg, Some(Color::Rgb(66, 50, 18)));
    let dim = ansi_line("\u{1b}[1;2;97mA\u{1b}[22;39mB");
    assert!(
        dim.spans[0]
            .style
            .add_modifier
            .contains(Modifier::BOLD | Modifier::DIM)
    );
    assert_eq!(dim.spans[0].style.fg, Some(Color::Indexed(15)));
    assert_eq!(dim.spans[1].style.fg, None);
    assert!(dim.spans[1].style.add_modifier.is_empty());
}

#[test]
fn stdout_is_split_into_capped_rows_without_carriage_returns() {
    let rows = parse_rows("one\r\ntwo\r\nthree\r\n", 2);
    assert_eq!(rows.iter().map(text).collect::<Vec<_>>(), ["one", "two"]);
    assert!(parse_rows("\n\n", 2).is_empty());
    assert!(parse_rows("", 2).is_empty());
}

#[test]
fn rows_are_truncated_to_the_terminal_width_with_an_ellipsis() {
    let rows = parse_rows(
        "\u{1b}[32mskills: alpha beta gamma delta\u{1b}[0m\nshort",
        2,
    );
    let mut terminal = ratatui::Terminal::new(TestBackend::new(12, 2)).unwrap();
    terminal
        .draw(|frame| draw(frame, frame.area(), &rows, false))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let first: String = (0..12).map(|x| buffer[(x, 0)].symbol()).collect();
    let second: String = (0..12).map(|x| buffer[(x, 1)].symbol()).collect();
    assert_eq!(first, "skills: alp…");
    assert_eq!(second.trim_end(), "short");
    assert_eq!(buffer[(0, 0)].fg, Color::Indexed(2));
}

fn full_payload() -> StatusLinePayload {
    StatusLinePayload {
        session_id: Some("session_fox_1".into()),
        session_file: Some("/home/u/.jcode/sessions/session_fox_1.json".into()),
        cwd: Some("/work".into()),
        workspace: Workspace {
            current_dir: Some("/work".into()),
            project_dir: Some("/work".into()),
        },
        jcode_home: Some("/home/u/.jcode".into()),
        provider: Some("Anthropic".into()),
        model: Some(ModelInfo {
            id: "claude-opus".into(),
            display_name: "claude-opus".into(),
        }),
        version: "1.4.0",
        effort: Some(Effort {
            level: "high".into(),
        }),
        context_window: ContextWindow::new(Some(200_000), Some(50_000)),
        columns: 120,
        skills: vec!["debug".into()],
    }
}

fn sorted_keys(value: &serde_json::Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

#[test]
fn payload_has_the_claude_compatible_shape() {
    let value = serde_json::to_value(full_payload()).unwrap();
    assert_eq!(
        sorted_keys(&value),
        [
            "columns",
            "context_window",
            "cwd",
            "effort",
            "jcode_home",
            "model",
            "provider",
            "session_file",
            "session_id",
            "skills",
            "version",
            "workspace",
        ]
    );
    for dropped in ["working_dir", "reasoning_effort", "transcript_path", "cost"] {
        assert!(value.get(dropped).is_none(), "{dropped}");
    }
    assert_eq!(value["cwd"], "/work");
    assert_eq!(
        sorted_keys(&value["workspace"]),
        ["current_dir", "project_dir"]
    );
    assert_eq!(value["workspace"]["current_dir"], "/work");
    assert_eq!(value["workspace"]["project_dir"], "/work");
    assert_eq!(sorted_keys(&value["model"]), ["display_name", "id"]);
    assert_eq!(value["model"]["id"], "claude-opus");
    assert_eq!(value["version"], "1.4.0");
    assert_eq!(value["effort"], serde_json::json!({ "level": "high" }));
    assert_eq!(
        sorted_keys(&value["context_window"]),
        [
            "context_window_size",
            "remaining_percentage",
            "used_percentage"
        ]
    );
    assert_eq!(value["context_window"]["context_window_size"], 200_000);
    assert_eq!(value["context_window"]["used_percentage"], 25.0);
    assert_eq!(value["context_window"]["remaining_percentage"], 75.0);
    assert_eq!(value["skills"], serde_json::json!(["debug"]));
    assert_eq!(value["columns"], 120);
    assert_eq!(value["provider"], "Anthropic");
    assert_eq!(value["jcode_home"], "/home/u/.jcode");
    assert_eq!(value["session_id"], "session_fox_1");
}

#[test]
fn payload_marks_unknown_values_as_null() {
    let value = serde_json::to_value(StatusLinePayload::default()).unwrap();
    assert!(value["cwd"].is_null());
    assert!(value["model"].is_null());
    assert!(value["effort"].is_null());
    assert!(value["context_window"].is_null());
    assert!(value["session_id"].is_null());
    assert!(value["workspace"]["current_dir"].is_null());
    assert!(value["workspace"]["project_dir"].is_null());
    assert_eq!(value["skills"], serde_json::json!([]));
    assert_eq!(value["columns"], 0);
}

#[test]
fn context_window_is_null_until_usage_is_known() {
    assert_eq!(ContextWindow::new(None, Some(10)), None);
    assert_eq!(ContextWindow::new(Some(0), Some(10)), None);

    let size_only = serde_json::to_value(ContextWindow::new(Some(1_000), None)).unwrap();
    assert_eq!(size_only["context_window_size"], 1_000);
    assert!(size_only["used_percentage"].is_null());
    assert!(size_only["remaining_percentage"].is_null());

    let over = ContextWindow::new(Some(1_000), Some(5_000)).unwrap();
    assert_eq!(over.used_percentage, Some(100.0));
    assert_eq!(over.remaining_percentage, Some(0.0));
    let odd = ContextWindow::new(Some(3), Some(1)).unwrap();
    assert_eq!(odd.used_percentage, Some(33.3));
    assert_eq!(odd.remaining_percentage, Some(66.7));
}

#[tokio::test]
async fn child_runs_in_the_session_dir_with_size_and_hook_guard_env() {
    let dir = std::env::temp_dir().join(format!("jcode-sl-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let report = if cfg!(windows) {
        "cd & echo %COLUMNS% %LINES% %JCODE_HOOKS_DISABLED%"
    } else {
        "pwd; echo $COLUMNS $LINES $JCODE_HOOKS_DISABLED"
    };
    let env = RunEnv {
        cwd: Some(dir.to_string_lossy().into_owned()),
        columns: 132,
        lines: 41,
    };
    let out = run_command(&shell(report), b"", &env, Duration::from_secs(10))
        .await
        .expect("command runs");
    let _ = std::fs::remove_dir_all(&dir);
    let mut lines = out.lines().map(str::trim);
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    let cwd = lines.next().unwrap();
    assert!(cwd.ends_with(&name), "cwd was {cwd:?}");
    assert_eq!(lines.next(), Some("132 41 1"));
}

#[tokio::test]
async fn unknown_size_is_not_exported_and_a_missing_dir_does_not_fail_the_run() {
    let size = if cfg!(windows) {
        "echo [%COLUMNS%]"
    } else {
        "echo [${COLUMNS-unset}]"
    };
    let env = RunEnv {
        cwd: Some("/definitely/not/a/jcode/dir".into()),
        columns: 0,
        lines: 0,
    };
    let out = run_command(&shell(size), b"", &env, Duration::from_secs(10))
        .await
        .expect("a missing session dir must not fail the run");
    assert!(
        !out.contains("[0]"),
        "columns 0 must not be exported: {out:?}"
    );
}

async fn run_to_completion(
    state: &mut StatusLineState,
    settings: &StatusLineSettings,
    at: Instant,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.finished.lock().unwrap().is_none() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    state.poll(Some(settings), trigger("a"), at, Default::default);
    assert!(!state.in_flight);
}

#[tokio::test]
async fn without_a_refresh_interval_only_events_rerun_the_command() {
    let settings = settings(shell("echo ready"), 10_000);
    let mut state = StatusLineState::default();
    let t0 = Instant::now();
    state.poll(Some(&settings), trigger("a"), t0, Default::default);
    assert!(state.in_flight, "the first run starts immediately");
    run_to_completion(&mut state, &settings, t0).await;

    let much_later = t0 + Duration::from_secs(3600);
    state.poll(Some(&settings), trigger("a"), much_later, Default::default);
    assert!(!state.in_flight, "no timer, no event: no rerun");
    assert!(!state.pending());

    let mut other = trigger("a");
    other.message_count = 1;
    state.poll(Some(&settings), other.clone(), much_later, Default::default);
    assert!(state.pending(), "an event schedules a debounced rerun");
    state.poll(
        Some(&settings),
        other,
        much_later + DEBOUNCE,
        Default::default,
    );
    assert!(state.in_flight);
}

#[tokio::test]
async fn a_refresh_interval_reruns_on_a_timer() {
    let mut settings = settings(shell("echo ready"), 10_000);
    settings.refresh = Some(Duration::from_secs(1));
    let mut state = StatusLineState::default();
    let t0 = Instant::now();
    state.poll(Some(&settings), trigger("a"), t0, Default::default);
    run_to_completion(&mut state, &settings, t0).await;

    state.poll(
        Some(&settings),
        trigger("a"),
        t0 + Duration::from_millis(900),
        Default::default,
    );
    assert!(!state.in_flight, "not due before the interval");
    state.poll(
        Some(&settings),
        trigger("a"),
        t0 + Duration::from_secs(1),
        Default::default,
    );
    assert!(state.in_flight, "due at the interval");
}

#[tokio::test]
async fn changing_the_command_reruns_and_drops_the_old_result() {
    let first = settings(shell("echo old"), 10_000);
    let second = settings(shell("echo new"), 10_000);
    let mut state = StatusLineState::default();
    let t0 = Instant::now();
    let with_command = |command: &str| StatusLineTrigger {
        command: Some(command.to_string()),
        ..trigger("a")
    };
    state.poll(Some(&first), with_command("old"), t0, Default::default);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.finished.lock().unwrap().is_none() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    state.poll(Some(&second), with_command("new"), t0, Default::default);
    assert!(
        state.rows().is_empty(),
        "the old command's output is dropped"
    );
    assert!(state.pending(), "the change schedules a rerun");
    state.poll(
        Some(&second),
        with_command("new"),
        t0 + DEBOUNCE,
        Default::default,
    );
    assert!(state.in_flight);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.rows().is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
        state.poll(
            Some(&second),
            with_command("new"),
            t0 + DEBOUNCE,
            Default::default,
        );
    }
    assert_eq!(state.rows().iter().map(text).collect::<Vec<_>>(), ["new"]);
}

#[test]
fn skills_come_from_skill_manage_loads_then_the_active_skill() {
    let tool = |action: &str, name: &str| crate::tui::DisplayMessage {
        role: "tool".into(),
        content: String::new(),
        tool_calls: Vec::new(),
        duration_secs: None,
        title: None,
        tool_data: Some(crate::message::ToolCall {
            name: "skill_manage".into(),
            input: serde_json::json!({ "action": action, "name": name }),
            ..Default::default()
        }),
    };
    let messages = vec![
        tool("load", "review"),
        tool("list", "ignored"),
        tool("read", "debug"),
        tool("load", "review"),
        crate::tui::DisplayMessage::system("not a tool"),
    ];
    assert_eq!(
        transcript_skills(&messages, Some("commit".into())),
        ["review", "debug", "commit"]
    );
    assert_eq!(
        transcript_skills(&messages, Some("debug".into())),
        ["review", "debug"]
    );
}

#[test]
fn layout_keeps_transcript_rows_on_short_terminals() {
    assert_eq!(reserved_height(2, 40, 6), 2);
    assert_eq!(reserved_height(2, 10, 6), 1);
    assert_eq!(reserved_height(2, 8, 6), 0);
    assert_eq!(reserved_height(0, 40, 6), 0);
}

#[tokio::test]
async fn command_output_is_returned_and_stdin_is_delivered() {
    let echo = if cfg!(windows) { "findstr ." } else { "cat" };
    let out = run_command(
        &shell(echo),
        b"{\"columns\":80}\n",
        &RunEnv::default(),
        Duration::from_secs(10),
    )
    .await;
    assert_eq!(out.as_deref().map(str::trim), Some("{\"columns\":80}"));
}

#[tokio::test]
async fn failures_and_timeouts_render_nothing() {
    let started = Instant::now();
    let slow = if cfg!(windows) {
        "ping -n 6 127.0.0.1 >NUL"
    } else {
        "sleep 5"
    };
    assert_eq!(
        run_command(
            &shell(slow),
            b"",
            &RunEnv::default(),
            Duration::from_millis(300)
        )
        .await,
        None
    );
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(
        run_command(
            &shell("echo partial && exit 3"),
            b"",
            &RunEnv::default(),
            Duration::from_secs(10)
        )
        .await,
        None
    );
    assert_eq!(
        run_command(
            &["jcode-status-line-missing-binary".to_string()],
            b"",
            &RunEnv::default(),
            Duration::from_secs(1)
        )
        .await,
        None
    );
}

#[tokio::test]
async fn poll_runs_the_command_and_publishes_rows() {
    let settings = settings(shell("echo ready"), 10_000);
    let mut state = StatusLineState::default();
    let start = Instant::now();
    assert!(!state.poll(Some(&settings), trigger("a"), start, Default::default));
    assert!(state.pending(), "first poll starts the initial run");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut changed = false;
    while !changed && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
        changed = state.poll(Some(&settings), trigger("a"), start, Default::default);
    }
    assert!(changed);
    assert_eq!(state.rows().iter().map(text).collect::<Vec<_>>(), ["ready"]);
    assert!(!state.pending());

    assert!(state.poll(None, trigger("a"), start, Default::default));
    assert!(state.rows().is_empty());
}

#[tokio::test]
async fn changes_are_debounced_and_stale_session_results_are_dropped() {
    let settings = settings(shell("echo row"), 10_000);
    let mut state = StatusLineState::default();
    let t0 = Instant::now();
    state.poll(Some(&settings), trigger("a"), t0, Default::default);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.pending() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if state.finished.lock().unwrap().is_some() {
            break;
        }
    }

    // The run finished for session "a", but the session switched before the
    // tick that collects it: the result must not be shown for "b".
    state.poll(Some(&settings), trigger("b"), t0, Default::default);
    assert!(state.rows().is_empty());
    assert!(state.pending(), "the switch schedules a debounced rerun");

    let early = t0 + DEBOUNCE / 2;
    state.poll(Some(&settings), trigger("b"), early, Default::default);
    assert!(!state.in_flight, "a rerun waits for the debounce window");
    state.poll(
        Some(&settings),
        trigger("b"),
        t0 + DEBOUNCE,
        Default::default,
    );
    assert!(state.in_flight);
}

#[test]
fn dcs_apc_pm_and_sos_strings_are_skipped_through_their_terminator() {
    let line = ansi_line(
        "a\u{1b}P1;2|DCSPAYLOAD\u{1b}\\b\u{1b}_APCPAYLOAD\u{1b}\\c\u{1b}^PMPAYLOAD\u{1b}\\d\u{1b}XSOSPAYLOAD\u{1b}\\e",
    );
    assert_eq!(text(&line), "abcde");
    assert_eq!(text(&ansi_line("x\u{1b}Pnever terminated")), "x");
    let osc = ansi_line("a\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{1b}\\b");
    assert_eq!(text(&osc), "alinkb");
}

fn big_output_command() -> Vec<String> {
    if cfg!(windows) {
        vec![
            "powershell".into(),
            "-NoProfile".into(),
            "-Command".into(),
            "[Console]::Out.Write('x' * 5000000)".into(),
        ]
    } else {
        shell("yes x | head -c 5000000")
    }
}

#[tokio::test]
async fn output_past_the_cap_is_discarded_not_fatal() {
    let out = run_command(
        &big_output_command(),
        b"",
        &RunEnv::default(),
        Duration::from_secs(30),
    )
    .await
    .expect("a chatty command must still render its first rows");
    assert_eq!(out.len(), MAX_STDOUT_BYTES);
    assert!(out.starts_with('x') || out.starts_with("x\n"));
}

#[tokio::test]
async fn a_grandchild_holding_stdout_does_not_blank_the_row() {
    let command = if cfg!(windows) {
        "echo quick& start /B ping -n 30 127.0.0.1"
    } else {
        "echo quick; sleep 30 &"
    };
    let started = Instant::now();
    let out = run_command(
        &shell(command),
        b"",
        &RunEnv::default(),
        Duration::from_secs(20),
    )
    .await;
    assert!(
        out.as_deref().is_some_and(|out| out.starts_with("quick")),
        "{out:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "waited {:?} for the grandchild",
        started.elapsed()
    );
}

fn live_processes_with_marker(marker: u32) -> usize {
    let output = if cfg!(windows) {
        let filter = format!("Name='ping.exe' AND CommandLine LIKE '%-n {marker} %'");
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "(Get-CimInstance Win32_Process -Filter \"{filter}\" | Measure-Object).Count"
                ),
            ])
            .output()
    } else {
        std::process::Command::new("sh")
            .args(["-c", &format!("pgrep -f 'sleep {marker}' | wc -l")])
            .output()
    }
    .expect("process listing runs");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap_or(usize::MAX)
}

#[tokio::test]
async fn a_timeout_kills_the_whole_process_tree() {
    let marker = 4000 + std::process::id() % 1000;
    let command = if cfg!(windows) {
        format!("ping -n {marker} 127.0.0.1 >NUL")
    } else {
        format!("sleep {marker} & wait")
    };
    let out = run_command(
        &shell(&command),
        b"",
        &RunEnv::default(),
        Duration::from_millis(1500),
    )
    .await;
    assert_eq!(out, None);
    let deadline = Instant::now() + Duration::from_secs(10);
    while live_processes_with_marker(marker) != 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        live_processes_with_marker(marker),
        0,
        "a grandchild outlived the timeout"
    );
}
