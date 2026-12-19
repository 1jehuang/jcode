//! Dashboard startup, background polling, and terminal lifecycle.

use super::*;

#[cfg(target_os = "linux")]
#[path = "replacement.rs"]
mod replacement;

pub(super) fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let onboarding = onboarding_dash::requested(&args);
    let sandbox = sandbox::requested(&args);
    anyhow::ensure!(
        !sandbox || !onboarding,
        "Choose sandbox or onboarding, not both"
    );
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "{}",
            if sandbox {
                sandbox::HELP
            } else if onboarding {
                onboarding_dash::HELP
            } else {
                HELP
            }
        );
        return Ok(());
    }
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let demo = args.iter().any(|a| a == "--demo");
    let dump_size = if args.iter().any(|a| a == "--dump") {
        Some(
            match value("--dump").filter(|value| !value.starts_with('-')) {
                Some(size) => parse_dump_size(&size)?,
                None => (120, 34),
            },
        )
    } else {
        None
    };
    // Sandbox has a separate read-only data source. Never load gateway
    // credentials, fetch sessions, or start the host/billing/history pollers.
    if sandbox {
        anyhow::ensure!(
            !args.iter().any(|a| a == "--logs"),
            "No logs in sandbox mode"
        );
        return sandbox::run(demo, dump_size);
    }
    let gateway_url = value("--gateway").unwrap_or_else(|| "http://127.0.0.1:8788".to_string());
    let admin_token = match value("--admin-token") {
        Some(token) => Some(token),
        None => load_admin_token()?,
    };

    if args.iter().any(|a| a == "--logs") {
        return print_logs(
            &gateway_url,
            admin_token.as_deref(),
            args.iter().any(|a| a == "--follow" || a == "-f"),
        );
    }

    let (snapshot, last_error) = if demo {
        (Some(demo_snapshot()), None)
    } else {
        match fetch_status(&gateway_url, admin_token.as_deref()) {
            Ok(snapshot) => (Some(snapshot), None),
            Err(error) => (None, Some(error.to_string())),
        }
    };

    let state = DashboardState {
        notice: None,
        gateway_url: gateway_url.clone(),
        demo,
        snapshot: snapshot.map(Snapshot::prepare),
        billing: Default::default(),
        aws_host: None,
        last_error,
        last_fetch_unix_s: now_unix_s(),
        poll_count: 1,
    };

    if let Some((w, h)) = dump_size {
        let view = View::default();
        let mut dump_state = state;
        if !onboarding {
            dump_state.aws_host = Some(fetch_aws_host());
        }
        let frame = if onboarding {
            onboarding_dash::dump(&view, &dump_state, w, h)?
        } else {
            dump(&view, &dump_state, w, h)?
        };
        print!("{frame}");
        return Ok(());
    }

    let (mut screen, mut view) = Screen::open()?;

    let shared = Arc::new(Mutex::new(state));
    if !demo && !onboarding {
        billing::start(Arc::clone(&shared));
        history::start(gateway_url.clone(), admin_token.clone());
    }
    let (refresh_tx, refresh_rx) = std::sync::mpsc::channel::<()>();

    // Background 1s real-time gateway poller + 15s AWS EC2 host poller.
    {
        let shared = Arc::clone(&shared);
        let url = gateway_url.clone();
        let admin_token = admin_token.clone();
        std::thread::spawn(move || {
            let mut last_aws = Instant::now() - Duration::from_secs(60);
            loop {
                if !demo {
                    match fetch_status(&url, admin_token.as_deref()) {
                        Ok(snap) => {
                            let snap = Snapshot::prepare(snap);
                            let mut s = dashboard_lock(&shared);
                            let previous = s.snapshot.replace(snap);
                            s.last_error = None;
                            s.last_fetch_unix_s = now_unix_s();
                            s.poll_count = s.poll_count.wrapping_add(1);
                            drop(s);
                            drop(previous);
                        }
                        Err(err) => {
                            let mut s = dashboard_lock(&shared);
                            s.last_error = Some(err.to_string());
                            s.last_fetch_unix_s = now_unix_s();
                            s.poll_count = s.poll_count.wrapping_add(1);
                        }
                    }
                }
                if !onboarding && last_aws.elapsed() >= Duration::from_secs(15) {
                    let host = fetch_aws_host();
                    dashboard_lock(&shared).aws_host = Some(host);
                    last_aws = Instant::now();
                }
                match refresh_rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    }

    loop {
        if let Some(error) = screen.reload(&view)? {
            dashboard_lock(&shared).last_error = Some(format!("Dashboard reload failed: {error}"));
        }
        let snap = dashboard_lock(&shared).clone();
        screen.terminal.draw(|f| {
            if onboarding {
                onboarding_dash::draw(f, &view, &snap)
            } else {
                draw(f, &view, &snap)
            }
        })?;
        let mut do_refresh = false;
        if let Some(k) = next_key()? {
            dashboard_lock(&shared).notice = None;
            if k.code == KeyCode::Enter
                && (onboarding
                    || (view.focus == Panel::Workers
                        && matches!(view.tabs[Panel::Workers as usize], 0 | 4 | 5 | 6)))
            {
                let target = snap.snapshot.as_ref().and_then(|s| {
                    if onboarding {
                        onboarding_dash::selected_session(s, &view)
                    } else if view.tabs[Panel::Workers as usize] == 6 {
                        history::selected_session(view.cursor[Panel::Workers as usize])
                    } else {
                        session_columns::selected_session(s, view.cursor[Panel::Workers as usize])
                    }
                    .map(|(t, id)| (s.email(&t).to_owned(), t, id))
                });
                if let Some((email, tenant, session)) = target {
                    let mut refresh = {
                        let (gateway_url, admin_token, shared, session) = (
                            gateway_url.clone(),
                            admin_token.clone(),
                            Arc::clone(&shared),
                            session.clone(),
                        );
                        let title = format!("{email} · {session}");
                        let mut source = transcript::ReplaySource::new(tenant, session);
                        move || -> Result<_> {
                            let snapshot = dashboard_lock(&shared).snapshot.clone();
                            let info = source.info(snapshot.as_deref().map(|s| &**s));
                            let saved =
                                source.fetch(&gateway_url, admin_token.as_deref(), &info)?;
                            source.to_session(&saved, &title, &info)
                        }
                    };
                    let result = refresh().and_then(|file| {
                        screen.mode.restore()?;
                        let shown = transcript::replay(file, &session, refresh);
                        screen.resume()?;
                        shown
                    });
                    if let Err(error) = result {
                        dashboard_lock(&shared).notice =
                            Some(format!("View session {session}: {error:#}"));
                    }
                }
            } else if onboarding {
                if !onboarding_dash::on_key(&mut view, k.code, k.modifiers, &mut do_refresh) {
                    break;
                }
            } else if !view.on_key(k.code, k.modifiers, &mut do_refresh) {
                break;
            }
        }
        if do_refresh {
            refresh_tx.send(()).context("dashboard poller stopped")?;
        }
    }

    screen.close()
}

pub(super) fn dashboard_lock(
    shared: &Mutex<DashboardState>,
) -> std::sync::MutexGuard<'_, DashboardState> {
    shared.lock().unwrap_or_else(|poisoned| {
        eprintln!("dashboard state lock poisoned, recovering last available snapshot");
        shared.clear_poison();
        poisoned.into_inner()
    })
}

pub(super) fn next_key() -> Result<Option<event::KeyEvent>> {
    if event::poll(Duration::from_millis(150))?
        && let Event::Key(k) = event::read()?
        && k.kind == KeyEventKind::Press
    {
        return Ok(Some(k));
    }
    Ok(None)
}

pub(super) struct Screen {
    pub terminal: Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    mode: TerminalMode,
    #[cfg(target_os = "linux")]
    watcher: Option<replacement::Watch>,
}

impl Screen {
    pub fn open() -> Result<(Self, View)> {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            eprintln!("Interactive mode needs a terminal. Use --dump for plain text.");
            std::process::exit(2);
        }
        #[cfg(target_os = "linux")]
        let view = replacement::saved_view();
        #[cfg(not(target_os = "linux"))]
        let view = View::default();
        enable_raw_mode()?;
        let mode = TerminalMode(true);
        let mut stdout = std::io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let terminal = Terminal::new(ratatui::backend::CrosstermBackend::new(stdout))?;
        Ok((
            Self {
                terminal,
                mode,
                #[cfg(target_os = "linux")]
                watcher: replacement::Watch::start(),
            },
            view,
        ))
    }

    pub fn reload(&mut self, _view: &View) -> Result<Option<std::io::Error>> {
        #[cfg(target_os = "linux")]
        if let Some(watch) = &mut self.watcher
            && watch.changed()
        {
            self.mode.restore()?;
            let error = watch.exec(_view);
            self.resume()?;
            return Ok(Some(error));
        }
        Ok(None)
    }

    fn resume(&mut self) -> Result<()> {
        enable_raw_mode()?;
        self.mode.0 = true;
        execute!(self.terminal.backend_mut(), EnterAlternateScreen)?;
        self.terminal.clear()?;
        Ok(())
    }

    pub fn close(mut self) -> Result<()> {
        self.mode.restore()
    }
}

/// Restore the terminal even if drawing, input, or a poller notification fails.
struct TerminalMode(bool);

impl TerminalMode {
    fn restore(&mut self) -> Result<()> {
        disable_raw_mode()?;
        execute!(
            std::io::stdout(),
            LeaveAlternateScreen,
            crossterm::cursor::Show
        )?;
        self.0 = false;
        Ok(())
    }
}

impl Drop for TerminalMode {
    fn drop(&mut self) {
        if self.0
            && let Err(error) = self.restore()
        {
            eprintln!("failed to restore dashboard terminal: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_dimensions_are_validated_instead_of_silently_defaulting() {
        assert_eq!(parse_dump_size("120x34").unwrap(), (120, 34));
        for invalid in ["wide", "1x", "0x24", "60x0", "-1x24", "65536x24"] {
            assert!(parse_dump_size(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_poisoned_dashboard_lock_keeps_the_last_snapshot_available() {
        let shared = Mutex::new(DashboardState {
            notice: None,
            gateway_url: "http://unused".into(),
            demo: true,
            snapshot: Some(Snapshot::prepare(demo_snapshot())),
            billing: Default::default(),
            aws_host: None,
            last_error: None,
            last_fetch_unix_s: 0,
            poll_count: 7,
        });
        let _panic = std::panic::catch_unwind(|| {
            let _guard = shared.lock().unwrap();
            panic!("simulate interrupted poller update");
        });
        assert_eq!(dashboard_lock(&shared).poll_count, 7);
        assert!(!shared.is_poisoned());
    }
}

fn parse_dump_size(size: &str) -> Result<(u16, u16)> {
    let (width, height) = size
        .split_once('x')
        .context("--dump size must be WIDTHxHEIGHT")?;
    let size = (width.parse()?, height.parse()?);
    anyhow::ensure!(
        size.0 > 0 && size.1 > 0,
        "--dump dimensions must be positive"
    );
    Ok(size)
}

/// `--logs [--follow]`: print the gateway's operator log via the admin API.
fn print_logs(gateway_url: &str, admin_token: Option<&str>, follow: bool) -> Result<()> {
    let mut after = 0;
    loop {
        let body = admin_get(
            gateway_url,
            admin_token,
            &format!("/v1/admin/logs?after={after}&limit=2000"),
            10,
        )?;
        for l in serde_json::from_slice::<Vec<jcode_serverless::gateway::oplog::LogLine>>(&body)? {
            let at = chrono::DateTime::from_timestamp(l.at_unix_s as i64, 0)
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_default();
            println!("{at}  {}", l.line);
            after = l.seq;
        }
        if !follow {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}
