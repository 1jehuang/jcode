use super::{App, DisplayMessage};
use std::sync::mpsc;

const INVITE: &str = "How are you liking Jcode?\nSay “Use the feedback tool” and tell me what worked or what got in your way. Add a rating out of 5 if you like.\nYour feedback goes to Jcode maintainers with your account. Please leave out private details.";

#[derive(Default)]
pub(super) struct Survey {
    pending: Option<mpsc::Receiver<String>>,
}

// Local dogfood override: a manually created file records the first three
// distinct sessions to reach prompt three. Never create it for ordinary users.
fn claim_preview(path: &std::path::Path, session: &str) -> std::io::Result<bool> {
    use std::io::{Read, Write};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .open(path)?;
    file.lock()?;
    let mut seen = String::new();
    (&file).take(4096).read_to_string(&mut seen)?;
    if seen.lines().count() >= 3 || seen.lines().any(|id| id == session) {
        return Ok(false);
    }
    writeln!(file, "{session}")?;
    Ok(true)
}

fn claim_local_preview(session: &str) -> bool {
    let dir = match crate::storage::jcode_dir() {
        Ok(dir) => dir,
        Err(error) => {
            crate::logging::debug(&format!("Cannot locate feedback preview: {error}"));
            return false;
        }
    };
    match claim_preview(&dir.join("feedback-preview"), session) {
        Ok(claimed) => claimed,
        // Most users have not opted in to the local override.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            crate::logging::debug(&format!("Cannot claim feedback preview: {error}"));
            false
        }
    }
}

impl App {
    pub(super) fn maybe_offer_experience_feedback(&mut self) {
        if self.is_replay
            || self.display_user_message_count != 3
            || self.last_stream_error.is_some()
            || !self.streaming.response_output.has_completed_text()
            || !jcode_env::var(crate::serverless_client::SERVERLESS_RUNTIME_ENV)
                .is_ok_and(|v| v == "serverless")
            || !crate::telemetry::is_enabled()
        {
            return;
        }
        let Some(session) = self.active_client_session_id().map(str::to_owned) else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.experience.pending = Some(rx);
        tokio::spawn(async move {
            let preview_session = session.clone();
            let preview =
                tokio::task::spawn_blocking(move || claim_local_preview(&preview_session))
                    .await
                    .unwrap_or_else(|error| {
                        crate::logging::debug(&format!("Feedback preview task failed: {error}"));
                        false
                    });
            let invited = preview
                || crate::serverless_client::claim_feedback_invitation(&session)
                    .await
                    .unwrap_or_else(|_| {
                        crate::logging::debug("Could not claim a feedback invitation");
                        false
                    });
            if invited && tx.send(session).is_err() {
                crate::logging::debug("Feedback invitation receiver has closed");
            }
        });
    }

    pub(super) fn poll_experience_feedback(&mut self) -> bool {
        let Some(rx) = &self.experience.pending else {
            return false;
        };
        let result = rx.try_recv();
        if matches!(result, Err(mpsc::TryRecvError::Empty)) {
            return false;
        }
        self.experience.pending = None;
        if let Ok(session) = result
            && self.active_client_session_id() == Some(&session)
            && !self.is_processing
            && self.display_user_message_count == 3
            && self.queued_messages.is_empty()
            && crate::telemetry::is_enabled()
        {
            self.push_display_message(DisplayMessage::system(INVITE.to_owned()));
            return true;
        }
        false
    }
}

#[test]
fn feedback_preview_is_local_opt_in_and_expires() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("feedback-preview");
    assert!(claim_preview(&file, "a").is_err());
    std::fs::write(&file, "")?;
    for id in ["a", "b", "c"] {
        assert!(claim_preview(&file, id)?);
        assert!(!claim_preview(&file, id)?);
    }
    assert!(!claim_preview(&file, "d")?);
    Ok(())
}
