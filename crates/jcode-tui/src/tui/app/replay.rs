use super::{App, DisplayMessage, ProcessingStatus, RunResult};
use crate::replay::{PaneReplayInput, ReplayEvent, TimelineEvent};
use crate::serverless::gateway::client_view::ClientView;
use crate::tui::backend::{RemoteEventState, ReplayRemoteState};
use crate::tui::terminal_events::EventStream;
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::{
    DefaultTerminal, Frame, Terminal, backend::TestBackend, buffer::Buffer, layout::Rect,
};
use std::time::{Duration, Instant};
use tokio::time::interval;

#[path = "replay_live.rs"]
mod live;

/// Anonymous route evidence from the selected dashboard row. Neither the
/// operator's local logins nor arbitrary text from a transcript belong here.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct ReplayStartup {
    pub host: Option<String>,
    pub runtime_version: Option<String>,
    pub client_version: Option<String>,
    pub monthly_used_pct: Option<u8>,
    pub source: String,
    pub accounts: Vec<ReplayAccount>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ReplayAccount {
    pub provider: String,
    pub method: Option<String>,
    #[serde(default)]
    pub active: bool,
}

/// Facts about a saved session that its transcript does not carry, recorded by
/// whoever exported it (e.g. the serverless dashboard). Optional and display only.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct ReplayFacts {
    /// A dashboard opens a scrollable transcript, not a timed animation.
    #[serde(default)]
    pub snapshot: bool,
    /// Client-reported display facts, never the viewer's local startup state.
    #[serde(default, deserialize_with = "read_client_view")]
    pub client_view: Option<ClientView>,
    #[serde(default, deserialize_with = "read_startup")]
    pub startup: Option<ReplayStartup>,
    /// Reconstructed background work, not a direct chat with the user.
    #[serde(default)]
    pub background: bool,
    /// A viewer CLI override must survive refresh, but cannot come from the file.
    #[serde(skip)]
    pub centered_override: Option<bool>,
    /// Where the session ran, shown as the machine badge (e.g. "serverless").
    #[serde(default)]
    pub machine: Option<String>,
    /// Cumulative API-equivalent cost of the session in USD.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    pub live_progress: Option<crate::serverless::gateway::LiveTurnProgress>,
    pub turn_started_at: Option<u64>,
}

fn read_startup<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ReplayStartup>, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    // Startup facts are optional display hints. Unsupported or oversized
    // metadata from another exporter must not prevent transcript replay.
    Ok(match serde_json::from_value::<ReplayStartup>(value) {
        Ok(startup) if startup.accounts.len() <= 16 => Some(startup),
        _ => None,
    })
}

// A newer dashboard can know surfaces or commands this viewer doesn't. Treat
// unsupported evidence as unavailable without losing the snapshot or its updates.
fn read_client_view<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ClientView>, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    Ok(match serde_json::from_value::<ClientView>(value) {
        Ok(view) if view.frame.cols > 0 && view.frame.rows > 0 => Some(view),
        _ => None,
    })
}

impl App {
    /// Attach exporter-supplied facts to an offline replay.
    pub fn set_replay_facts(&mut self, facts: ReplayFacts) {
        if self.is_replay
            && facts.snapshot
            && let Some(centered) = facts
                .centered_override
                .or_else(|| facts.client_view.as_ref().map(|view| view.frame.centered))
        {
            self.centered = centered;
        }
        self.replay_facts = Some(facts);
    }

    pub(super) fn replay_facts(&self) -> Option<&ReplayFacts> {
        self.replay_facts.as_ref()
    }
}

pub(super) async fn run_replay(
    mut app: App,
    mut terminal: DefaultTerminal,
    timeline: Vec<TimelineEvent>,
    speed: f64,
) -> Result<RunResult> {
    let mut event_stream = EventStream::new();
    let mut redraw_period = super::super::redraw_interval(&app);
    let mut redraw_interval = interval(redraw_period);
    let mut remote = ReplayRemoteState::default();

    let mut replay_events = crate::replay::timeline_to_replay_events(&timeline);
    let mut updates = live::start(&mut app, &mut replay_events);
    let mut opening_header = app.auto_scroll_paused;
    let mut poll = interval(Duration::from_millis(400));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut event_index: usize = 0;
    let mut paused = false;
    let mut replay_speed = speed;
    let mut next_event_at: Option<tokio::time::Instant> = Some(tokio::time::Instant::now());
    let mut replay_turn_id: u64 = 0;

    loop {
        let desired_redraw = super::super::redraw_interval(&app);
        if desired_redraw != redraw_period {
            redraw_period = desired_redraw;
            redraw_interval = interval(redraw_period);
        }

        terminal.draw(|frame| crate::tui::ui::draw(frame, &app))?;
        if std::mem::take(&mut opening_header) && crate::tui::ui::last_max_scroll() == 0 {
            app.follow_chat_bottom();
        }

        if app.should_quit {
            break;
        }

        let replay_done = event_index >= replay_events.len();

        tokio::select! {
            _ = poll.tick(), if updates.is_some() && !paused => {
                if let Some(updates) = &mut updates {
                    updates.poll(&mut app);
                }
            }
            _ = redraw_interval.tick() => {
                let ops = app.stream_buffer.flush();
                app.apply_stream_ops(ops);
            }
            event = event_stream.next() => {
                if let Some(Ok(event)) = event {
                    handle_replay_input(&mut app, event, replay_done, &mut paused, &mut replay_speed, &mut next_event_at);
                }
            }
            _ = async {
                if let Some(target) = next_event_at {
                    tokio::time::sleep_until(target).await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if !paused && !replay_done => {
                if event_index < replay_events.len() {
                    let replay_event = replay_events[event_index].1.clone();
                    apply_replay_event(&mut app, &mut remote, &replay_event, &mut replay_turn_id, None);

                    event_index += 1;

                    if event_index < replay_events.len() {
                        let next_delay = replay_events[event_index].0;
                        let adjusted = (next_delay as f64 / replay_speed) as u64;
                        next_event_at = Some(tokio::time::Instant::now() + Duration::from_millis(adjusted));
                    } else {
                        next_event_at = None;
                        app.is_processing = false;
                        app.status = ProcessingStatus::Idle;
                    }
                }
            }
        }
    }

    Ok(RunResult {
        reload_session: None,
        rebuild_session: None,
        update_session: None,
        restart_session: None,
        restart_local_session: None,
        hibernate_session: None,
        cloud_handoff: None,
        exit_code: None,
        session_id: if app.is_remote {
            app.remote_session_id.clone()
        } else {
            Some(app.session.id.clone())
        },
    })
}

pub(super) async fn run_swarm_replay(
    mut terminal: DefaultTerminal,
    panes: Vec<PaneReplayInput>,
    speed: f64,
    centered_override: Option<bool>,
) -> Result<()> {
    if panes.is_empty() {
        anyhow::bail!("No swarm replay panes to render");
    }

    let mut panes: Vec<SwarmReplayPane> = panes
        .into_iter()
        .map(|pane| SwarmReplayPane::new(pane, centered_override))
        .collect();
    let mut event_stream = EventStream::new();
    let mut redraw_period = Duration::from_millis(16);
    let mut redraw_interval = interval(redraw_period);
    let mut paused = false;
    let mut replay_speed = speed.clamp(0.1, 20.0);
    let mut sim_time_ms = 0.0;
    let mut last_tick = Instant::now();
    let total_duration_ms = panes
        .iter()
        .map(SwarmReplayPane::total_duration_ms)
        .fold(0.0, f64::max);
    let mut should_quit = false;

    loop {
        terminal.draw(|frame| {
            draw_swarm_replay_frame(frame, &mut panes, sim_time_ms);
        })?;

        if should_quit {
            break;
        }

        let replay_done = panes.iter().all(SwarmReplayPane::is_done);
        if !paused && !replay_done {
            let elapsed = last_tick.elapsed();
            sim_time_ms = (sim_time_ms + elapsed.as_secs_f64() * 1000.0 * replay_speed)
                .min(total_duration_ms.max(0.0));
            last_tick = Instant::now();
        } else {
            last_tick = Instant::now();
        }

        tokio::select! {
            _ = redraw_interval.tick() => {}
            event = event_stream.next() => {
                if let Some(Ok(event)) = event {
                    handle_swarm_replay_input(
                        &mut terminal,
                        event,
                        replay_done,
                        &mut should_quit,
                        &mut paused,
                        &mut replay_speed,
                        &mut last_tick,
                    );
                }
            }
        }

        let desired_redraw = if paused {
            Duration::from_millis(33)
        } else {
            Duration::from_millis(16)
        };
        if desired_redraw != redraw_period {
            redraw_period = desired_redraw;
            redraw_interval = interval(redraw_period);
        }
    }

    Ok(())
}

fn handle_replay_input(
    app: &mut App,
    event: Event,
    replay_done: bool,
    paused: &mut bool,
    replay_speed: &mut f64,
    next_event_at: &mut Option<tokio::time::Instant>,
) {
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.should_quit = true;
            }
            KeyCode::Char('q') | KeyCode::Esc => {
                app.should_quit = true;
            }
            KeyCode::Home if app.replay_facts().is_some_and(|f| f.snapshot) => {
                app.scroll_up(usize::MAX);
            }
            KeyCode::End if app.replay_facts().is_some_and(|f| f.snapshot) => {
                app.follow_chat_bottom();
            }
            KeyCode::Char(' ') => {
                *paused = !*paused;
                if !*paused && !replay_done {
                    *next_event_at = Some(tokio::time::Instant::now());
                }
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                *replay_speed = (*replay_speed * 1.5).min(20.0);
            }
            KeyCode::Char('-') => {
                *replay_speed = (*replay_speed / 1.5).max(0.1);
            }
            _ => {
                if let Some(amount) = app.scroll_keys.scroll_amount(key.code, key.modifiers) {
                    if amount < 0 {
                        app.scroll_up((-amount) as usize);
                    } else {
                        app.scroll_down(amount as usize);
                    }
                }
            }
        },
        Event::Mouse(mouse) => {
            app.handle_mouse_event(mouse);
        }
        Event::Resize(_, _) => {}
        _ => {}
    }
}

fn handle_swarm_replay_input(
    _terminal: &mut DefaultTerminal,
    event: Event,
    replay_done: bool,
    should_quit: &mut bool,
    paused: &mut bool,
    replay_speed: &mut f64,
    last_tick: &mut Instant,
) {
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                *should_quit = true;
            }
            KeyCode::Char('q') | KeyCode::Esc => {
                *should_quit = true;
            }
            KeyCode::Char(' ') => {
                *paused = !*paused;
                *last_tick = Instant::now();
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                *replay_speed = (*replay_speed * 1.5).min(20.0);
                *last_tick = Instant::now();
            }
            KeyCode::Char('-') => {
                *replay_speed = (*replay_speed / 1.5).max(0.1);
                *last_tick = Instant::now();
            }
            KeyCode::Right if replay_done => {
                *should_quit = true;
            }
            _ => {}
        },
        Event::Resize(_, _) => {
            *last_tick = Instant::now();
        }
        _ => {}
    }
}

struct SwarmReplayPane {
    app: App,
    remote: ReplayRemoteState,
    event_schedule: Vec<(f64, ReplayEvent)>,
    event_cursor: usize,
    replay_turn_id: u64,
}

impl SwarmReplayPane {
    fn new(input: PaneReplayInput, centered_override: Option<bool>) -> Self {
        let event_schedule = schedule_replay_events(&input.timeline);
        let mut app = App::new_for_replay_silent(input.session);
        if let Some(centered) = centered_override {
            app.set_centered(centered);
        }
        Self {
            app,
            remote: ReplayRemoteState::default(),
            event_schedule,
            event_cursor: 0,
            replay_turn_id: 0,
        }
    }

    fn total_duration_ms(&self) -> f64 {
        self.event_schedule.last().map(|(t, _)| *t).unwrap_or(0.0)
    }

    fn is_done(&self) -> bool {
        self.event_cursor >= self.event_schedule.len()
    }

    fn advance_to(&mut self, sim_time_ms: f64) {
        while self.event_cursor < self.event_schedule.len()
            && self.event_schedule[self.event_cursor].0 <= sim_time_ms
        {
            let event = self.event_schedule[self.event_cursor].1.clone();
            apply_replay_event(
                &mut self.app,
                &mut self.remote,
                &event,
                &mut self.replay_turn_id,
                Some(sim_time_ms),
            );
            self.event_cursor += 1;
        }

        if self.is_done() {
            self.app.is_processing = false;
            self.app.status = ProcessingStatus::Idle;
        }

        update_replay_elapsed_override(&mut self.app, sim_time_ms);
    }

    fn render_buffer(&self, width: u16, height: u16) -> Result<Buffer> {
        let backend = TestBackend::new(width.max(1), height.max(1));
        let mut terminal = Terminal::new(backend)?;
        let completed = terminal.draw(|frame| crate::tui::render_frame(frame, &self.app))?;
        // Preserve deferred image markers and skip flags until the outer frame
        // has blitted every pane. TestBackend's post-diff buffer loses them.
        Ok(completed.buffer.clone())
    }
}

fn schedule_replay_events(timeline: &[TimelineEvent]) -> Vec<(f64, ReplayEvent)> {
    let mut abs_time_ms = 0.0;
    crate::replay::timeline_to_replay_events(timeline)
        .into_iter()
        .map(|(delay_ms, event)| {
            abs_time_ms += delay_ms as f64;
            (abs_time_ms, event)
        })
        .collect()
}

fn draw_swarm_replay_frame(frame: &mut Frame<'_>, panes: &mut [SwarmReplayPane], sim_time_ms: f64) {
    // Pin the theme for the pass; this path bypasses `ui::draw`.
    let _theme_pin = jcode_tui_style::theme::pin_theme_for_frame();
    jcode_tui_mermaid::begin_terminal_image_frame();
    draw_swarm_replay_panes(frame, panes, sim_time_ms);
    // One finish_frame pass per frame, mirroring `ui::draw`: it fills explicit
    // theme backgrounds and applies either terminal adaptation or the custom
    // palette pass. The old call site ran adapt_buffer_for_display here and a
    // second finish_frame at the loop, so a light-mode frame was adapted twice
    // and custom theme colors were flipped away from their hand-picked values.
    jcode_tui_style::finish_frame(frame.buffer_mut());
    crate::tui::ui::adapt_buffer_for_emoji_preference(frame.buffer_mut());
    jcode_tui_mermaid::finish_terminal_image_frame(frame.buffer_mut());
}

fn draw_swarm_replay_panes(frame: &mut Frame<'_>, panes: &mut [SwarmReplayPane], sim_time_ms: f64) {
    let area = frame.area().intersection(*frame.buffer_mut().area());
    crate::tui::color_support::clear_buf(area, frame.buffer_mut());
    if panes.is_empty() || area.width == 0 || area.height == 0 {
        return;
    }

    let pane_count = panes.len() as u16;
    let cols = if pane_count <= 2 { pane_count } else { 2 };
    let rows = pane_count.div_ceil(cols).max(1);
    let pane_width = (area.width / cols).max(1);
    let pane_height = (area.height / rows).max(1);

    for (idx, pane) in panes.iter_mut().enumerate() {
        pane.advance_to(sim_time_ms);

        let idx = idx as u16;
        let col = idx % cols;
        let row = idx / cols;
        let x = area.x + col * pane_width;
        let y = area.y + row * pane_height;
        let pane_area = Rect::new(
            x,
            y,
            if col == cols - 1 {
                area.width - (x - area.x)
            } else {
                pane_width
            },
            if row == rows - 1 {
                area.height - (y - area.y)
            } else {
                pane_height
            },
        );

        let rendered = jcode_tui_mermaid::with_image_frame_offset(pane_area.x, pane_area.y, || {
            pane.render_buffer(pane_area.width, pane_area.height)
        });
        if let Ok(buf) = rendered {
            blit_buffer(frame.buffer_mut(), pane_area, &buf);
        }
    }
}

fn blit_buffer(dst: &mut Buffer, area: Rect, src: &Buffer) {
    for sy in 0..area.height.min(src.area.height) {
        for sx in 0..area.width.min(src.area.width) {
            let dx = area.x + sx;
            let dy = area.y + sy;
            if let (Some(src_cell), Some(dst_cell)) = (src.cell((sx, sy)), dst.cell_mut((dx, dy))) {
                *dst_cell = src_cell.clone();
            }
        }
    }
}

fn begin_replay_request(app: &mut App, remote: &mut impl RemoteEventState) {
    // A saved assistant message is one request, even when several tool rounds
    // share a single Done. A new draft must not display the last one's usage.
    app.mark_stream_usage_call_boundary();
    remote.reset_call_output_tokens_seen();
    app.reset_streaming_tps();
    app.streaming.streaming_input_tokens = 0;
    app.streaming.streaming_output_tokens = 0;
    app.streaming.streaming_cache_read_tokens = None;
    app.streaming.streaming_cache_creation_tokens = None;
}

pub(super) fn apply_replay_event(
    app: &mut App,
    remote: &mut impl RemoteEventState,
    replay_event: &ReplayEvent,
    replay_turn_id: &mut u64,
    replay_processing_started_ms: Option<f64>,
) {
    match replay_event {
        ReplayEvent::UserMessage { text } => {
            // Timelines carry the provider role, not the stored display role.
            // Keep synthetic reminders consistent with live chat and resume.
            app.push_display_message(match crate::todo::auto_poke_display_summary(text) {
                Some(summary) => DisplayMessage::system(summary),
                None => DisplayMessage::user(text),
            });
        }
        ReplayEvent::StartProcessing { usage_unavailable } => {
            begin_replay_request(app, remote);
            app.cost.incomplete |= *usage_unavailable;
            app.cost.tokens_partial |= *usage_unavailable;
            *replay_turn_id += 1;
            app.current_message_id = Some(*replay_turn_id);
            app.is_processing = true;
            app.processing_started = Some(Instant::now());
            app.status = ProcessingStatus::Thinking(Instant::now());
            app.replay_processing_started_ms = replay_processing_started_ms;
        }
        ReplayEvent::MemoryInjection {
            summary,
            content,
            count: _,
        } => {
            let display = DisplayMessage::memory(summary.clone(), content.clone());
            app.push_display_message(display);
        }
        ReplayEvent::DisplayMessage {
            role,
            title,
            content,
        } => {
            if role == "todos" {
                app.restore_replay_todos_json(content);
            }
            if role == "swarm" {
                app.swarm_enabled = true;
            }
            app.push_display_message(DisplayMessage {
                role: role.clone(),
                content: content.clone(),
                tool_calls: vec![],
                duration_secs: None,
                title: title.clone(),
                tool_data: None,
            });
        }
        ReplayEvent::SwarmStatus { members } => {
            app.swarm_enabled = true;
            app.remote_swarm_members = members.clone();
        }
        ReplayEvent::SwarmPlan {
            swarm_id,
            version,
            items,
        } => {
            app.swarm_enabled = true;
            app.swarm_plan_swarm_id = Some(swarm_id.clone());
            app.swarm_plan_version = Some(*version);
            app.swarm_plan_items = items.clone();
        }
        ReplayEvent::Server(server_event) => {
            // Older or edited timelines can omit Thinking entirely. Each
            // historical TokenUsage still represents a separate final report.
            if let crate::protocol::ServerEvent::TokenUsage { .. } = server_event
                && !app.streaming.streaming_usage_call_reset_pending
            {
                begin_replay_request(app, remote);
            }
            if let crate::protocol::ServerEvent::ToolDone {
                name,
                output,
                error,
                ..
            } = server_event
                && name == "todo"
                && error.is_none()
            {
                app.restore_replay_todos_json(output);
            }
            if let crate::protocol::ServerEvent::TextDelta { text } = server_event {
                if !text.is_empty() {
                    app.append_streaming_text(text);
                    if matches!(app.status, ProcessingStatus::Thinking(_)) {
                        app.status = ProcessingStatus::Streaming;
                    }
                    app.last_stream_activity = Some(Instant::now());
                }
            } else if let crate::protocol::ServerEvent::Done { .. } = server_event {
                // The timeline numbers Done per finished reply, while
                // StartProcessing advances per assistant message (tool rounds
                // included). Settle the turn replay actually started, or the
                // terminal is ignored as unrelated and the final reply is lost.
                let done = crate::protocol::ServerEvent::Done {
                    id: app.current_message_id.unwrap_or(*replay_turn_id),
                };
                app.handle_server_event(done, remote);
            } else {
                app.handle_server_event(server_event.clone(), remote);
            }
        }
    }
}

pub(super) fn update_replay_elapsed_override(app: &mut App, sim_time_ms: f64) {
    if let Some(start_ms) = app.replay_processing_started_ms {
        let elapsed_ms = (sim_time_ms - start_ms).max(0.0);
        app.replay_elapsed_override = Some(Duration::from_millis(elapsed_ms as u64));
    } else {
        app.replay_elapsed_override = None;
    }
}

#[cfg(test)]
mod tests {
    use super::schedule_replay_events;
    use crate::replay::{ReplayEvent, TimelineEvent, TimelineEventKind};

    #[test]
    fn swarm_replay_composes_classic_images_into_distinct_panes() {
        const CHILD: &str = "JCODE_TEST_SWARM_REPLAY_CLASSIC_CHILD";
        if jcode_env::var_os(CHILD).is_none() {
            // The renderer dependency is not cfg(test), so exercise its actual
            // Zellij detection in a child process rather than changing this
            // test runner's process-wide environment or global picker.
            let home = tempfile::tempdir().unwrap();
            let test_name = std::thread::current()
                .name()
                .expect("named test thread")
                .to_owned();
            let output = jcode_env::command(std::env::current_exe().unwrap())
                .args(["--exact", &test_name, "--nocapture"])
                .env(CHILD, "1")
                .env("JCODE_HOME", home.path())
                .env("ZELLIJ", "1")
                .env("TERM", "xterm-kitty")
                .env("JCODE_ZELLIJ_KITTY_IMAGES", "1")
                .env_remove("HERDR_ENV")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "isolated swarm replay regression failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("SWARM_CLASSIC_REPLAY_VERIFIED"),
                "isolated test did not execute the replay assertions"
            );
            return;
        }

        use super::{
            Buffer, DisplayMessage, PaneReplayInput, SwarmReplayPane, draw_swarm_replay_frame,
        };
        use ratatui::{
            Terminal,
            backend::{Backend, CrosstermBackend, TestBackend},
            layout::Rect,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        jcode_tui_mermaid::force_test_kitty_picker();
        let temporary = tempfile::tempdir().unwrap();
        let image_path = temporary.path().join("synthetic.png");
        image::RgbaImage::from_pixel(80, 80, image::Rgba([20, 120, 220, 255]))
            .save(&image_path)
            .unwrap();
        let hash = jcode_tui_mermaid::register_external_image(&image_path, 80, 80);
        let mut panes: Vec<_> = (0..2)
            .map(|index| {
                let session = crate::session::Session::create_with_id(
                    format!("synthetic_replay_image_{index}"),
                    None,
                    None,
                );
                let mut pane = SwarmReplayPane::new(
                    PaneReplayInput {
                        session,
                        timeline: vec![],
                    },
                    Some(false),
                );
                pane.app.diagram_mode = crate::config::DiagramDisplayMode::None;
                pane.app.push_display_message(DisplayMessage {
                    role: "assistant".to_string(),
                    content: jcode_tui_mermaid::image_widget_placeholder_markdown(hash),
                    tool_calls: vec![],
                    duration_secs: None,
                    title: None,
                    tool_data: None,
                });
                pane
            })
            .collect();
        let mut terminal = Terminal::new(TestBackend::new(160, 50)).unwrap();
        let mut previous = Buffer::empty(Rect::new(0, 0, 160, 50));
        let placement = regex::Regex::new("\x1b\\[(\\d+);(\\d+)H\x1b_Ga=p,").unwrap();
        for frame_index in 0..2 {
            let composed = terminal
                .draw(|frame| draw_swarm_replay_frame(frame, &mut panes, 0.0))
                .unwrap()
                .buffer
                .clone();
            let mut wire = Vec::new();
            CrosstermBackend::new(&mut wire)
                .draw(previous.diff(&composed).into_iter())
                .unwrap();
            let wire = String::from_utf8(wire).unwrap();
            let positions: Vec<_> = placement
                .captures_iter(&wire)
                .map(|capture| {
                    (
                        capture[1].parse::<u16>().unwrap(),
                        capture[2].parse::<u16>().unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                positions.len(),
                2,
                "both replay panes must retain their image placement"
            );
            assert!(
                positions[0].1 <= 80,
                "first placement must stay in the left pane"
            );
            assert!(
                positions[1].1 > 80,
                "second placement must translate into the right pane"
            );
            assert_eq!(positions[0].0, positions[1].0);
            assert!(!wire.contains("jcode-image="));
            assert!(!wire.contains("U=1"));
            if frame_index != 0 {
                assert!(
                    !wire.contains("a=t,"),
                    "unchanged replay panes must reuse uploaded pixels"
                );
                assert_eq!(wire.matches("a=d,d=i,").count(), 2);
                assert!(wire.rfind("a=d,d=i,").unwrap() < wire.find("a=p,").unwrap());
            }
            previous = composed;
        }
        drop(panes);
        jcode_tui_mermaid::clear_image_state();
        let _ = jcode_tui_mermaid::take_terminal_image_cleanup_payload();
        println!("SWARM_CLASSIC_REPLAY_VERIFIED");
    }

    #[test]
    fn schedule_replay_events_accumulates_relative_delays() {
        let timeline = vec![
            TimelineEvent {
                t: 0,
                kind: TimelineEventKind::UserMessage {
                    text: "hi".to_string(),
                },
            },
            TimelineEvent {
                t: 250,
                kind: TimelineEventKind::Thinking {
                    duration: 250,
                    usage_unavailable: false,
                },
            },
            TimelineEvent {
                t: 500,
                kind: TimelineEventKind::StreamText {
                    text: "there".to_string(),
                    speed: 80,
                },
            },
        ];

        let scheduled = schedule_replay_events(&timeline);
        assert_eq!(scheduled.len(), 4);
        assert_eq!(scheduled[0].0, 0.0);
        assert_eq!(scheduled[1].0, 250.0);
        assert_eq!(scheduled[2].0, 500.0);
        assert!(scheduled[3].0 > scheduled[2].0);
        assert!(matches!(scheduled[0].1, ReplayEvent::UserMessage { .. }));
        assert!(matches!(
            scheduled[1].1,
            ReplayEvent::StartProcessing { .. }
        ));
        assert!(matches!(scheduled[2].1, ReplayEvent::Server(_)));
        assert!(matches!(scheduled[3].1, ReplayEvent::Server(_)));
    }

    #[tokio::test]
    async fn replay_receipts_accumulate_per_round_not_per_turn_or_model() {
        use super::{PaneReplayInput, SwarmReplayPane};
        use serde_json::json;

        let session = serde_json::from_value(json!({
            "id":"timed-replay-receipts", "model":"claude-sonnet-4-5", "provider_key":"anthropic",
            "created_at":"2026-01-01T00:00:00Z", "updated_at":"2026-01-01T00:01:00Z",
            "messages":[
                {"id":"a", "role":"assistant", "content":[
                    {"type":"tool_use", "id":"t", "name":"read", "input":{}}
                ], "token_usage":{"input_tokens":1000, "output_tokens":50,
                    "cache_read_input_tokens":80, "prompt_tokens":1000, "metered_cost_nanos":125000000}},
                {"id":"r", "role":"user", "content":[
                    {"type":"tool_result", "tool_use_id":"t", "content":"ok"}
                ]},
                {"id":"b", "role":"assistant", "content":[{"type":"text", "text":"answer"}],
                    "token_usage":{"input_tokens":5, "output_tokens":2, "metered_cost_nanos":250000000}}
            ]
        })).unwrap();
        let timeline = crate::replay::export_timeline(&session);
        let mut pane = SwarmReplayPane::new(PaneReplayInput { session, timeline }, None);
        assert_eq!(pane.app.cost.total_cost, 0.0, "do not preload future usage");
        let first_report = pane
            .event_schedule
            .iter()
            .find(|(_, event)| {
                matches!(
                    event,
                    ReplayEvent::Server(crate::protocol::ServerEvent::TokenUsage { .. })
                )
            })
            .unwrap()
            .0;
        pane.advance_to(first_report);
        assert_eq!(pane.app.cost.total_cost, 0.125);
        assert_eq!(pane.app.token_accounting.total_input_tokens, 1000);
        pane.advance_to(pane.total_duration_ms());
        let app = &pane.app;
        assert_eq!(app.cost.total_cost, 0.375);
        assert!(app.cost.priced && app.cost.price_available());
        assert_eq!(app.token_accounting.total_input_tokens, 1005);
        assert_eq!(app.token_accounting.total_output_tokens, 52);
        assert_eq!(app.token_accounting.total_cache_read_tokens, 80);
        // This first request's input was inclusive, unlike the final model.
        assert_eq!(app.observed_session_tokens(), (1005, 52));
        assert!(!app.cost.tokens_partial());
        assert_eq!(app.streaming.streaming_cache_read_tokens, None);
        assert!(app.session.messages.is_empty(), "replay is display only");
        assert!(
            app.display_messages()
                .iter()
                .any(|msg| msg.role == "meta" && msg.content.contains("$0.2500"))
        );
    }

    #[tokio::test]
    async fn replay_receipts_edited_timeline_without_thinking_separates_final_reports() {
        let timeline: Vec<TimelineEvent> = serde_json::from_str(
            r#"[
            {"t":0,"event":"token_usage","input":16,"output":8,"metered_cost_nanos":500000000},
            {"t":1,"event":"token_usage","input":3,"output":2,"metered_cost_nanos":125000000},
            {"t":2,"event":"token_usage","input":1,"output":1}
        ]"#,
        )
        .unwrap();
        let mut session =
            crate::session::Session::create_with_id("edited-replay".into(), None, None);
        session.model = Some("claude-sonnet-4-5".into());
        session.provider_key = Some("anthropic".into());
        let mut app = super::App::new_for_replay_silent(session);
        let mut remote = super::ReplayRemoteState::default();
        let mut turn = 0;
        for (_, event) in crate::replay::timeline_to_replay_events(&timeline) {
            super::apply_replay_event(&mut app, &mut remote, &event, &mut turn, None);
        }
        assert_eq!(app.token_accounting.total_input_tokens, 20);
        assert_eq!(app.token_accounting.total_output_tokens, 11);
        assert_eq!(app.cost.total_cost, 0.625);
        assert!(!app.cost.price_available());
        assert_eq!(app.response_api_value(), None);
    }

    #[test]
    fn final_reply_after_tool_rounds_is_committed() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let t = |t, kind| TimelineEvent { t, kind };
        let timeline = vec![
            t(0, TimelineEventKind::UserMessage { text: "go".into() }),
            t(
                10,
                TimelineEventKind::Thinking {
                    duration: 1,
                    usage_unavailable: false,
                },
            ),
            t(
                20,
                TimelineEventKind::ToolStart {
                    name: "bash".into(),
                    input: serde_json::json!({}),
                },
            ),
            t(
                30,
                TimelineEventKind::ToolDone {
                    name: "bash".into(),
                    output: "ok".into(),
                    is_error: false,
                },
            ),
            t(
                40,
                TimelineEventKind::Thinking {
                    duration: 1,
                    usage_unavailable: false,
                },
            ),
            t(
                50,
                TimelineEventKind::StreamText {
                    text: "FINAL REPLY".into(),
                    speed: 80,
                },
            ),
            t(60, TimelineEventKind::Done),
        ];
        let mut app =
            super::App::new_for_replay_silent(crate::session::Session::create(None, None));
        let mut remote = super::ReplayRemoteState::default();
        let mut turn = 0;
        for (_, event) in crate::replay::timeline_to_replay_events(&timeline) {
            super::apply_replay_event(&mut app, &mut remote, &event, &mut turn, None);
        }
        assert!(
            app.display_messages()
                .iter()
                .any(|m| m.content.contains("FINAL REPLY")),
            "final reply missing from replay transcript"
        );
    }
}
