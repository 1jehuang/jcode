//! The guided login enables hosted mode on the *next* launch. Carry only
//! committed setup enums, once, to the first new window of that same account.
use super::{Action, App, Choice, Event, MAX_ACTIONS, Observation, hosted_launch, push};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek},
    path::PathBuf,
};

const MAX_AGE: u64 = 24 * 60 * 60;
const MAX_BYTES: u64 = 16 * 1024;

struct Pending(PathBuf);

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

    fn write(file: &File, events: &[Event]) -> anyhow::Result<()> {
        let choices: Vec<_> = events
            .iter()
            .filter_map(|event| match event.action {
                Action::Setup(choice) => Some((event.at_unix_s, choice)),
                _ => None,
            })
            .collect();
        anyhow::ensure!(!choices.is_empty());
        serde_json::to_writer(file, &choices)?;
        Ok(())
    }

    fn stage(&self, events: &[Event]) -> anyhow::Result<File> {
        // Unlike normal config writes, do not retain a .bak of this one-shot log.
        let parent = self
            .0
            .parent()
            .ok_or_else(|| anyhow::anyhow!("missing setup directory"))?;
        let tmp = tempfile::NamedTempFile::new_in(parent)?;
        Self::write(tmp.as_file(), events)?;
        Ok(tmp.persist(&self.0)?)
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
            let file = File::open(&claimed)?;
            file.try_lock_shared()?;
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
    pub(in crate::tui::app) fn stage_setup_for_hosted_launch(&mut self, account: &str) {
        if hosted_launch() || !self.can_record_ui() {
            return;
        }
        if let Some(pending) = Pending::for_account(account) {
            match pending.stage(&self.observation.actions) {
                Ok(file) => self.observation.pending_setup = Some(file),
                Err(_) => crate::logging::debug("Could not persist first-run choices"),
            }
        }
    }
}

impl Observation {
    pub(super) fn finish_setup(&mut self) {
        // Only update the original inode. A second terminal may already have
        // claimed or replaced the handoff while the picker was open.
        let Some(mut file) = self.pending_setup.take() else {
            return;
        };
        let mut update = || -> anyhow::Result<()> {
            file.try_lock()?;
            file.rewind()?;
            file.set_len(0)?;
            Pending::write(&file, &self.actions)
        };
        if update().is_err() {
            crate::logging::debug("Could not append the final first-run choice");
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
