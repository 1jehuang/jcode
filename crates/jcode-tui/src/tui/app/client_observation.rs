//! Only coarse committed actions and layout facts. No command arguments,
//! composer text, picker labels, key events, or terminal contents.
use super::{App, onboarding_flow::OnboardingPhase};
use crate::serverless::gateway::client_view::{
    Action, Choice, Command, Event, Frame, Header, MAX_ACTIONS, Report, Surface,
};
use crate::serverless_client::{self, SERVERLESS_RUNTIME_ENV, SERVERLESS_TENANT_ENV};
use crate::tui::PickerKind;
use std::ops::Range;
use tokio::sync::watch;

mod handoff;

thread_local! {
    static HEADER: std::cell::Cell<Header> = const { std::cell::Cell::new(Header::Hidden) };
}

// A welcome screen or full-screen overlay bypasses the transcript renderer.
// Reset before each primary paint, not when a preview or a cache is built.
pub(in crate::tui) fn begin_frame() {
    HEADER.set(Header::Hidden);
}

pub(in crate::tui) fn note_viewport(banner: &Range<usize>, visible: Range<usize>) {
    HEADER.set(if banner.is_empty() || visible.is_empty() {
        Header::Hidden
    } else if visible.start >= banner.end {
        Header::ScrolledOff
    } else if visible.end > banner.start {
        Header::Visible
    } else {
        Header::Hidden
    });
}

struct Attachment {
    session: String,
    tenant: String,
    publisher: Option<watch::Sender<Report>>,
}

#[derive(Default)]
pub(super) struct Observation {
    // First paint and input may precede both grant exchange and History.
    actions: Vec<Event>,
    skipped: u64,
    header_seen: bool,
    attachment: Option<Attachment>,
    pending_setup: Option<std::fs::File>,
    #[cfg(test)]
    capture_only: bool,
}

fn push(actions: &mut Vec<Event>, skipped: &mut u64, event: Event) {
    if actions.len() == MAX_ACTIONS {
        actions.remove(0);
        *skipped += 1;
    }
    actions.push(event);
}

fn hosted_launch() -> bool {
    jcode_env::var(SERVERLESS_RUNTIME_ENV).is_ok_and(|value| value == "serverless")
}

impl Observation {
    fn append(&mut self, action: Action) {
        let event = Event {
            at_unix_s: chrono::Utc::now().timestamp() as u64,
            action,
        };
        if let Some(tx) = self.attachment.as_ref().and_then(|a| a.publisher.as_ref()) {
            // A command can close or switch the window without another paint.
            tx.send_modify(|report| {
                push(&mut report.actions, &mut report.skipped, event);
                report.revision += 1;
            });
        } else {
            push(&mut self.actions, &mut self.skipped, event);
        }
    }

    fn paint(&mut self, frame: Frame) {
        self.header_seen |= frame.header == Header::Visible;
        let Some(attachment) = self.attachment.as_mut() else {
            return;
        };
        if let Some(tx) = &attachment.publisher {
            tx.send_if_modified(|report| {
                if report.frame == frame {
                    return false;
                }
                report.frame = frame;
                report.header_seen |= self.header_seen;
                report.revision += 1;
                true
            });
            return;
        }
        let initial = Report {
            writer: rand::random(),
            revision: 1,
            frame,
            header_seen: self.header_seen,
            skipped: self.skipped,
            actions: self.actions.clone(),
        };
        #[cfg(test)]
        if self.capture_only {
            attachment.publisher = Some(watch::channel(initial).0);
            self.actions.clear();
            return;
        }
        match serverless_client::client_view::publish(
            &attachment.session,
            &attachment.tenant,
            initial,
        ) {
            Ok(tx) => {
                self.actions.clear();
                attachment.publisher = Some(tx);
            }
            Err(_) => {
                // No usable client grant. Never try to acquire one just for replay.
                self.attachment = None;
            }
        }
    }
}

impl App {
    fn can_record_ui(&self) -> bool {
        if self.is_replay
            || self.onboarding_sim_active()
            || self.onboarding_preview_mode
            || crate::tui::is_ssh_remote()
        {
            return false;
        }
        #[cfg(test)]
        if self.observation.capture_only {
            return true;
        }
        crate::telemetry::TelemetryCategory::Features.enabled()
    }

    /// A SessionId alone can be provisional. Wait for authoritative hosted
    /// History, then keep the first real frame even when no turn ever follows.
    pub(super) fn observe_hosted_history(&mut self, empty: bool) {
        if !self.is_remote
            || !hosted_launch()
            || !self.is_serverless_session()
            || self.is_replay
            || crate::tui::is_ssh_remote()
        {
            return;
        }
        let (Some(session), Ok(tenant)) = (
            self.remote_session_id.as_deref(),
            jcode_env::var(SERVERLESS_TENANT_ENV),
        ) else {
            return;
        };
        if !crate::serverless::gateway::valid_session_id(session) {
            return;
        }
        if let Some(previous) = &self.observation.attachment {
            if previous.session == session && previous.tenant == tenant {
                return;
            }
            self.observation = Observation::default();
        }
        let enabled = self.can_record_ui();
        if empty
            && self.resume_session_id.is_none()
            && !self.onboarding_sim_active()
            && !self.onboarding_preview_mode
        {
            self.observation.claim_setup(&tenant, enabled);
        }
        if enabled {
            self.observation.attachment = Some(Attachment {
                session: session.to_owned(),
                tenant,
                publisher: None,
            });
        }
    }

    fn observed_surface(&self) -> Surface {
        if self.help_scroll.is_some() {
            return Surface::Help;
        }
        if self.session_picker_overlay.is_some() {
            return if matches!(
                self.onboarding_phase(),
                Some(OnboardingPhase::StartChoice { .. })
            ) {
                Surface::StartChoice
            } else {
                Surface::SessionPicker
            };
        }
        if self.login_picker_overlay.is_some() || self.pending_login.is_some() {
            return Surface::Login;
        }
        if let Some(picker) = self.inline_interactive_state.as_ref() {
            return match picker.kind {
                PickerKind::Model => Surface::ModelPicker,
                PickerKind::Login => Surface::Login,
                PickerKind::Usage | PickerKind::Account => Surface::Chat,
            };
        }
        match self.onboarding_phase() {
            Some(OnboardingPhase::Login { import: Some(_) }) => Surface::Import,
            Some(OnboardingPhase::Login { .. } | OnboardingPhase::LoginOpenAi { .. }) => {
                Surface::Login
            }
            Some(OnboardingPhase::Serverless { .. }) => Surface::Serverless,
            Some(OnboardingPhase::ContinuePrompt { .. }) => Surface::Continue,
            _ => Surface::Chat,
        }
    }

    pub(super) fn note_displayed_frame(&mut self, area: ratatui::layout::Rect) {
        if !self.is_remote
            || area.is_empty()
            || !hosted_launch()
            || self.is_replay
            || self.onboarding_sim_active()
            || self.onboarding_preview_mode
        {
            return;
        }
        let frame = Frame {
            cols: area.width,
            rows: area.height,
            centered: self.centered,
            header: HEADER.get(),
            surface: self.observed_surface(),
        };
        // Do not stat feature markers at animation frequency. The publisher
        // independently rechecks consent before every network operation.
        if let Some(attachment) = &self.observation.attachment {
            if self.remote_session_id.as_deref() != Some(&attachment.session)
                || !self.is_serverless_session()
            {
                return;
            }
            if attachment
                .publisher
                .as_ref()
                .is_some_and(|tx| tx.borrow().frame == frame)
            {
                return;
            }
        } else if frame.header != Header::Visible || self.observation.header_seen {
            return;
        }
        if self.can_record_ui() {
            self.observation.paint(frame);
        } else {
            self.observation = Observation::default();
        }
    }

    pub(super) fn draw_connecting<B: ratatui::backend::Backend>(
        &mut self,
        terminal: &mut ratatui::Terminal<B>,
    ) -> anyhow::Result<()>
    where
        B::Error: Send + Sync + 'static,
    {
        let completed = terminal.draw(|frame| crate::tui::ui::draw(frame, self))?;
        self.note_displayed_frame(completed.buffer.area);
        Ok(())
    }

    pub(super) fn note_setup_choice(&mut self, choice: Choice) {
        if self.can_record_ui() {
            self.observation.append(Action::Setup(choice));
            if matches!(
                choice,
                Choice::ReviewRecentProject | Choice::StartNewSession
            ) {
                self.observation.finish_setup();
            }
        }
    }

    pub(super) fn note_client_action(&mut self, action: Action) {
        #[cfg(test)]
        if self.observation.capture_only && self.can_record_ui() {
            self.observation.append(action);
            return;
        }
        if self.is_remote
            && hosted_launch()
            && self.can_record_ui()
            && (self.observation.attachment.is_none() || self.is_serverless_session())
        {
            self.observation.append(action);
        }
    }

    pub(super) fn builtin_action(input: &str) -> Option<Action> {
        let token = input.split_whitespace().next()?;
        if !token.starts_with('/') {
            return None;
        }
        Command::named(token).map(Action::Command)
    }

    pub(super) fn note_picker_command(&mut self) {
        if self.pending_login.is_none()
            && self.pending_account_input.is_none()
            && let Some(action) = Self::builtin_action(&self.input)
        {
            self.note_client_action(action);
        }
    }

    #[cfg(test)]
    pub(super) fn capture_setup_for_test(&mut self) {
        self.observation.capture_only = true;
    }

    #[cfg(test)]
    pub(super) fn captured_view(&self) -> Option<Report> {
        let tx = self.observation.attachment.as_ref()?.publisher.as_ref()?;
        Some(tx.borrow().clone())
    }

    #[cfg(test)]
    pub(super) fn setup_choices(&self) -> Vec<Choice> {
        self.observation
            .actions
            .iter()
            .filter_map(|e| match e.action {
                Action::Setup(choice) => Some(choice),
                _ => None,
            })
            .collect()
    }
}
