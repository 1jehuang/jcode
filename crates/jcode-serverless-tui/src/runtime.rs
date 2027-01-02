//! Dashboard startup, background polling, and terminal lifecycle.

use super::*;
use jcode_serverless::gateway::oplog::LogLine;
use std::sync::mpsc;
use std::task::Waker;

mod input;
mod job;
mod open;
mod status;
pub(super) use input::Events;
pub(super) use job::Job;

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
    if errors::requested(&args) {
        anyhow::ensure!(
            !onboarding && !sandbox,
            "Use the Sessions dashboard for error administration"
        );
    }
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
        None if demo && !args.iter().any(|a| a == "--logs") => None,
        None => load_admin_token()?,
    };

    if errors::requested(&args) {
        return errors::run(&args, &gateway_url, admin_token.as_deref(), demo);
    }
    if args.iter().any(|a| a == "--logs") {
        return print_logs(
            &gateway_url,
            admin_token.as_deref(),
            args.iter().any(|a| a == "--follow" || a == "-f"),
        );
    }

    let mut state = DashboardState {
        gateway_url: gateway_url.clone(),
        demo,
        ..Default::default()
    };
    if demo {
        state.snapshot = Some(Snapshot::prepare(demo_snapshot()));
        state.history = Arc::new(history::Saved {
            loaded: true,
            ..Default::default()
        });
    }
    if let Some((w, h)) = dump_size {
        if !demo {
            // A one-shot dump needs both results, but neither depends on the other.
            let mut host = None;
            let result = std::thread::scope(|scope| {
                if !onboarding {
                    scope.spawn(|| host = Some(aws::fetch(&aws::region())));
                }
                admin::fetch_status(&gateway_url, admin_token.as_deref(), &mut Vec::new())
                    .map(Snapshot::prepare)
            });
            state.publish(result);
            state.aws_host = host;
        }
        let view = View::default();
        let frame = if onboarding {
            onboarding_dash::dump(&view, &state, w, h)?
        } else {
            dump(&view, &state, w, h)?
        };
        print!("{frame}");
        return Ok(());
    }

    interactive(state, admin_token, onboarding)
}

fn interactive(state: DashboardState, admin_token: Option<String>, onboarding: bool) -> Result<()> {
    let (mut screen, mut view) = Screen::open()?;
    let mut events = Events::new();
    let demo = state.demo;
    if onboarding {
        view.tabs[0] %= onboarding_dash::FILTERS.len();
    }
    let mut displayed = state.clone();
    let shared = Arc::new(Mutex::new(state));
    if !demo && !onboarding {
        billing::start(shared.clone());
        aws::start(shared.clone());
    }
    // The first request runs in this poller too. Opening the terminal never
    // waits on a gateway, and startup does not issue two back-to-back reads.
    let poller = (!demo).then(|| {
        status::Poller::start(
            shared.clone(),
            displayed.gateway_url.clone(),
            admin_token.clone(),
            events.waker.clone(),
        )
    });
    let mut history = history::Poller::new(events.waker.clone());
    let mut loader = open::Loader::new(events.waker.clone());
    let mut editor: Option<errors::Editor> = None;
    let mut saving: Option<Job<Result<String>>> = None;
    let mut quit_after_save = false;
    let mut reselect = false;
    let mut viewport = session_columns::Viewport::default();
    let mut dirty = true;
    let mut next_draw = Instant::now();
    let mut manual = false;
    loop {
        if editor.is_none()
            && saving.is_none()
            && let Some(error) = screen.reload(&view)?
        {
            displayed.notice = Some(format!("Dashboard reload failed: {error}"));
            dirty = true;
        }
        if !demo && !onboarding {
            dirty |= history.update(
                &mut displayed,
                view.history_visible(),
                manual,
                admin_token.as_deref(),
            );
        }
        manual = false;
        if let Some(result) = loader.poll() {
            let shown = result.and_then(|ready| {
                events.suspend();
                ready.show(&mut screen)
            });
            displayed.notice = shown.err().map(|e| format!("{e:#}"));
            dirty = true;
        }
        if let Some(result) = Job::take(&mut saving, || {
            Err(anyhow::anyhow!("Save interrupted, check Errors"))
        }) {
            if quit_after_save && result.is_ok() {
                return screen.close();
            }
            quit_after_save = false;
            displayed.notice = Some(result.unwrap_or_else(|e| format!("{e:#}")));
            if let Some(poller) = &poller {
                poller.refresh()?;
            }
            dirty = true;
        }
        // Freeze the edited row, not the status poller. Never resolve the
        // session which happens to occupy this cursor after a refresh.
        if editor.is_none() {
            let previous = (view.tabs[0] == errors::TAB)
                .then(|| displayed.snapshot.clone())
                .flatten();
            if displayed.sync(&shared, Instant::now() >= next_draw, poller.as_ref()) {
                if let (Some(before), Some(after)) = (previous, &displayed.snapshot)
                    && !Arc::ptr_eq(&before, after)
                    && !errors::follow(&before, after, &mut view.cursor[0])
                {
                    reselect = true;
                    displayed.notice = Some(
                        "Selected error changed. Move the cursor or refresh before acting.".into(),
                    );
                }
                dirty = true;
            }
        } else if Instant::now() >= next_draw {
            dirty = true;
        }
        if dirty {
            view.clamp_cursors(&displayed, onboarding);
            let mut animated = false;
            screen.terminal.draw(|f| {
                if onboarding {
                    onboarding_dash::draw(f, &view, &displayed);
                } else {
                    if let Some(draft) = &editor {
                        displayed.notice =
                            Some(draft.prompt(f.area().width.saturating_sub(2) as usize));
                    }
                    animated = draw_cached(f, &view, &displayed, &mut viewport);
                    if editor.is_some() {
                        errors::Editor::render_hint(f);
                    }
                }
            })?;
            next_draw = Instant::now()
                + if animated {
                    SPINNER_TICK
                } else if !demo && displayed.snapshot.is_some() && displayed.last_error.is_none() {
                    // The next request starts one second after publication.
                    // Let it update the clocks instead of flashing an old
                    // frame just before it arrives. Slow reads still age.
                    Duration::from_millis(1150)
                } else {
                    Duration::from_secs(1)
                };
            dirty = false;
        }
        let mut deadline = next_draw;
        #[cfg(target_os = "linux")]
        if editor.is_none()
            && saving.is_none()
            && let Some(watch) = &screen.watcher
        {
            deadline = deadline.min(watch.deadline());
        }
        if view.history_visible()
            && let Some(next) = history.deadline()
        {
            deadline = deadline.min(next);
        }
        let input = events.read(deadline.saturating_duration_since(Instant::now()))?;
        dirty |= input.resized;
        for key in input.keys {
            if reselect && matches!(key.code, KeyCode::Char('R') | KeyCode::Enter) {
                continue;
            }
            if saving.is_some() {
                quit_after_save |= matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
                    || (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL));
                continue;
            }
            if let Some(mut draft) = editor.take() {
                dirty = true;
                if key.code == KeyCode::Esc
                    || (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL))
                {
                    displayed.notice = None;
                } else if draft.edit(key) {
                    let Some(token) = admin_token.clone().filter(|t| !t.trim().is_empty()) else {
                        displayed.notice = Some("Admin token required".into());
                        editor = Some(draft);
                        continue;
                    };
                    saving = Some(Job::spawn(&events.waker, move || draft.save(&token)));
                    displayed.notice = Some("Saving resolution…".into());
                } else {
                    editor = Some(draft);
                }
                continue;
            }
            if !onboarding
                && key.code == KeyCode::Char('R')
                && view.focus == Panel::Workers
                && view.tabs[0] == errors::TAB
                && !loader.pending()
            {
                match errors::Editor::start(&displayed, view.cursor[0]) {
                    Ok(draft) => editor = Some(draft),
                    Err(e) => displayed.notice = Some(e.to_string()),
                }
                dirty = true;
                continue;
            }
            if key.code == KeyCode::Enter {
                if !loader.pending()
                    && let Some(notice) = loader.open(
                        &displayed,
                        &view,
                        onboarding,
                        &shared,
                        admin_token.as_deref(),
                    )
                {
                    displayed.notice = Some(notice);
                    dirty = true;
                }
                continue;
            }
            if key.code == KeyCode::Esc && loader.pending() {
                loader.cancel();
                displayed.notice = None;
                dirty = true;
                continue;
            }
            let before = view;
            let keep_running = if onboarding {
                onboarding_dash::on_key(&mut view, key.code, key.modifiers, &mut manual)
            } else {
                view.on_key(key.code, key.modifiers, &mut manual)
            };
            if !keep_running {
                return screen.close();
            }
            view.clamp_cursors(&displayed, onboarding);
            if view != before {
                reselect = false;
                loader.cancel();
                dirty = true;
            }
            if manual {
                reselect = false;
            }
            if !loader.pending() && !reselect {
                dirty |= displayed.notice.take().is_some();
            }
        }
        if manual && let Some(poller) = &poller {
            poller.refresh()?;
        }
    }
}

impl DashboardState {
    /// Pollers own the latest telemetry. Notices, history and Enter selection
    /// belong to the UI and stay consistent with the last frame until a swap.
    fn sync(&mut self, shared: &Mutex<Self>, tick: bool, poller: Option<&status::Poller>) -> bool {
        let latest = dashboard_lock(shared);
        if !tick && self.poll_count == latest.poll_count {
            return false;
        }
        let next = Self {
            notice: self.notice.take(),
            history: self.history.clone(),
            ..latest.clone()
        };
        drop(latest);
        if let Some(poller) = poller
            && let Some(old) = self.snapshot.take()
            && !next
                .snapshot
                .as_ref()
                .is_some_and(|new| Arc::ptr_eq(&old, new))
        {
            poller.retire(old);
        }
        *self = next;
        true
    }

    /// Return the retired generation for destruction outside the short lock.
    fn publish(&mut self, result: Result<Arc<Snapshot>>) -> Option<Arc<Snapshot>> {
        self.poll_count = self.poll_count.wrapping_add(1);
        match result {
            Ok(snapshot) => {
                self.last_fetch_unix_s = now_unix_s();
                self.last_error = None;
                self.snapshot.replace(snapshot)
            }
            Err(error) => {
                self.last_error = Some(error.to_string());
                None
            }
        }
    }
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

pub(super) struct Screen {
    pub terminal: Terminal<ratatui::backend::CrosstermBackend<std::io::BufWriter<std::io::Stdout>>>,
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
        let writer = std::io::BufWriter::with_capacity(64 * 1024, stdout);
        let terminal = Terminal::new(ratatui::backend::CrosstermBackend::new(writer))?;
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
    let fetch = |after: u64| -> Result<Vec<LogLine>> {
        let path = format!("/v1/admin/logs?after={after}&limit=2000");
        let body = admin_get(gateway_url, admin_token, &path, 10)?;
        Ok(serde_json::from_slice(&body)?)
    };
    // A wrong URL or token fails here. Later failures are outages.
    let mut lines = fetch(0)?;
    let mut last = None;
    let mut failing = false;
    loop {
        for l in lines {
            let at = chrono::DateTime::from_timestamp(l.at_unix_s as i64, 0)
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_default();
            println!("{at}  {}", l.line);
            last = Some(l);
        }
        if !follow {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(2));
        lines = match unseen_logs(last.as_ref(), fetch) {
            Ok(lines) => {
                failing = false;
                lines
            }
            Err(error) => {
                if !std::mem::replace(&mut failing, true) {
                    eprintln!("gateway log fetch failed, retrying: {error:#}");
                }
                Vec::new()
            }
        };
    }
}

/// Lines after `last`. A restarted gateway numbers its lines from 1 again, so
/// read everything it has unless `last` is still there under its number.
fn unseen_logs(
    last: Option<&LogLine>,
    fetch: impl Fn(u64) -> Result<Vec<LogLine>>,
) -> Result<Vec<LogLine>> {
    if let Some(last) = last {
        let mut lines = fetch(last.seq.saturating_sub(1))?;
        if lines.first() == Some(last) {
            lines.remove(0);
            return Ok(lines);
        }
    }
    fetch(0)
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
    fn followed_logs_continue_after_a_gateway_restart_without_repeats() {
        let line = |seq: u64, text: &str| LogLine {
            seq,
            at_unix_s: 1,
            line: text.into(),
        };
        let unseen = |last: Option<&LogLine>, ring: &[LogLine]| {
            unseen_logs(last, |after| {
                Ok(ring.iter().filter(|l| l.seq > after).cloned().collect())
            })
            .unwrap()
        };
        let old = [line(1, "a"), line(2, "b"), line(3, "c")];
        assert_eq!(unseen(None, &old), old);
        assert_eq!(unseen(Some(&old[1]), &old), [line(3, "c")]);
        assert!(unseen(Some(&old[2]), &old).is_empty());
        // The last printed line fell out of the ring, so all of it is newer.
        assert_eq!(unseen(Some(&old[0]), &old[1..]), old[1..]);

        let restarted = [line(1, "d"), line(2, "e"), line(3, "f"), line(4, "g")];
        assert!(unseen(Some(&old[2]), &[]).is_empty());
        for lines in [&restarted[..1], &restarted[..]] {
            assert_eq!(unseen(Some(&old[2]), lines), lines);
        }
    }

    #[test]
    fn new_generations_wake_the_view_and_failed_polls_keep_last_good_data() {
        let shared = Mutex::new(DashboardState::default());
        let mut view = DashboardState {
            notice: Some("loading".into()),
            ..Default::default()
        };
        let list = view.history.clone();
        let original = Snapshot::prepare(demo_snapshot());
        assert!(!view.sync(&shared, false, None));
        assert!(view.sync(&shared, true, None));
        assert!(
            dump(&View::default(), &view, 120, 30)
                .unwrap()
                .contains("Connecting")
        );
        dashboard_lock(&shared).publish(Ok(original.clone()));
        assert!(view.sync(&shared, false, None));
        assert!(!view.sync(&shared, false, None));
        assert!(Arc::ptr_eq(view.snapshot.as_ref().unwrap(), &original));
        dashboard_lock(&shared).last_fetch_unix_s = 123;
        dashboard_lock(&shared).publish(Err(anyhow::anyhow!("timeout")));
        assert!(view.sync(&shared, false, None));
        assert_eq!(view.last_fetch_unix_s, 123);
        assert!(Arc::ptr_eq(view.snapshot.as_ref().unwrap(), &original));
        assert!(
            dump(&View::default(), &view, 120, 30)
                .unwrap()
                .contains("Stale")
        );
        dashboard_lock(&shared).publish(Ok(Snapshot::prepare(demo_snapshot())));
        assert!(view.sync(&shared, false, None));
        assert!(!Arc::ptr_eq(view.snapshot.as_ref().unwrap(), &original));
        assert!(view.last_error.is_none());
        assert!(Arc::ptr_eq(&view.history, &list));
        assert_eq!(view.notice.as_deref(), Some("loading"));
    }

    #[test]
    fn a_poisoned_dashboard_lock_keeps_the_last_snapshot_available() {
        let shared = Mutex::new(DashboardState {
            notice: None,
            gateway_url: "http://unused".into(),
            demo: true,
            snapshot: Some(Snapshot::prepare(demo_snapshot())),
            poll_count: 7,
            ..Default::default()
        });
        let _panic = std::panic::catch_unwind(|| {
            let _guard = shared.lock().unwrap();
            panic!("simulate interrupted poller update");
        });
        assert_eq!(dashboard_lock(&shared).poll_count, 7);
        assert!(!shared.is_poisoned());
    }
}
