//! The guided login enables hosted mode on the *next* launch. Carry only
//! committed setup enums, once, to the first new window of that same account.
use super::{Action, App, Choice, Event, MAX_ACTIONS, Observation, hosted_launch, push};
use sha2::{Digest, Sha256};
use std::{io::Read, path::PathBuf};

const MAX_AGE: u64 = 24 * 60 * 60;
const MAX_BYTES: u64 = 16 * 1024;

pub(super) struct Pending(PathBuf);

impl Pending {
    fn for_account(tenant: &str) -> Option<Self> {
        if tenant.trim().is_empty() {
            return None;
        }
        let home = match crate::storage::jcode_dir() {
            Ok(home) => home,
            Err(_) => return None,
        };
        let key = Sha256::digest(tenant.as_bytes());
        Some(Self(home.join(format!("setup-choices-{key:x}.json"))))
    }

    fn save(&self, events: &[Event]) {
        let choices: Vec<_> = events
            .iter()
            .filter_map(|event| match event.action {
                Action::Setup(choice) => Some((event.at_unix_s, choice)),
                _ => None,
            })
            .collect();
        if !choices.is_empty() && crate::storage::write_json_secret(&self.0, &choices).is_err() {
            crate::logging::debug("Could not persist first-run choices");
        }
    }

    fn take(self, enabled: bool) -> anyhow::Result<Vec<(u64, Choice)>> {
        // A second terminal opening at the same time must not claim this log.
        let claimed = self
            .0
            .with_extension(format!("claimed-{:016x}", rand::random::<u64>()));
        match std::fs::rename(self.0, &claimed) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e.into()),
        }
        let read = || -> anyhow::Result<Vec<(u64, Choice)>> {
            if !enabled {
                return Ok(vec![]);
            }
            let meta = std::fs::symlink_metadata(&claimed)?;
            anyhow::ensure!(meta.is_file() && meta.len() <= MAX_BYTES);
            let file = std::fs::File::open(&claimed)?;
            let rows: Vec<(u64, Choice)> = serde_json::from_reader(file.take(MAX_BYTES))?;
            let now = chrono::Utc::now().timestamp() as u64;
            anyhow::ensure!(
                rows.len() <= MAX_ACTIONS
                    && rows
                        .iter()
                        .all(|(at, _)| *at <= now && now - *at <= MAX_AGE)
            );
            Ok(rows)
        };
        let result = read();
        std::fs::remove_file(claimed)?;
        result
    }
}

impl App {
    pub(in crate::tui::app) fn stage_setup_for_hosted_launch(&mut self) {
        if hosted_launch() || !self.can_record_ui() {
            return;
        }
        #[cfg(test)]
        if self.observation.capture_only {
            return;
        }
        use crate::subscription_catalog::{JCODE_ACCOUNT_ID_ENV, JCODE_ENV_FILE};
        let Some(account) = crate::provider_catalog::load_env_value_from_env_or_config(
            JCODE_ACCOUNT_ID_ENV,
            JCODE_ENV_FILE,
        ) else {
            return;
        };
        if let Some(pending) = Pending::for_account(&account) {
            pending.save(&self.observation.actions);
            self.observation.pending_setup = Some(pending);
        }
    }
}

impl Observation {
    pub(super) fn update_setup(&self) {
        // A final start-choice can follow the successful account login.
        if let Some(pending) = &self.pending_setup
            && pending.0.is_file()
        {
            pending.save(&self.actions);
        }
    }

    pub(super) fn claim_setup(&mut self, tenant: &str, enabled: bool) {
        let Some(pending) = Pending::for_account(tenant) else {
            return;
        };
        let choices = match pending.take(enabled) {
            Ok(choices) => choices,
            Err(_) => {
                crate::logging::debug("Discarded unavailable or stale first-run choices");
                return;
            }
        };
        if choices.is_empty() {
            return;
        }
        let current = std::mem::take(&mut self.actions);
        for (at_unix_s, choice) in choices {
            push(
                &mut self.actions,
                &mut self.skipped,
                Event {
                    at_unix_s,
                    action: Action::Setup(choice),
                },
            );
        }
        for event in current {
            push(&mut self.actions, &mut self.skipped, event);
        }
    }
}
