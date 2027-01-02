use anyhow::Result;
use jcode_agent_runtime::{SoftInterruptMessage, SoftInterruptSource};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSoftInterrupt {
    content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<(String, String)>,
    urgent: bool,
    source: PersistedSoftInterruptSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PersistedSoftInterruptSource {
    JarvisUser,
    User,
    System,
    BackgroundTask,
    PeerMessage,
    FileActivity,
}

impl From<SoftInterruptSource> for PersistedSoftInterruptSource {
    fn from(value: SoftInterruptSource) -> Self {
        match value {
            SoftInterruptSource::User => Self::User,
            SoftInterruptSource::JarvisUser => Self::JarvisUser,
            SoftInterruptSource::System => Self::System,
            SoftInterruptSource::BackgroundTask => Self::BackgroundTask,
            SoftInterruptSource::PeerMessage => Self::PeerMessage,
            SoftInterruptSource::FileActivity => Self::FileActivity,
        }
    }
}

impl From<PersistedSoftInterruptSource> for SoftInterruptSource {
    fn from(value: PersistedSoftInterruptSource) -> Self {
        match value {
            PersistedSoftInterruptSource::User => Self::User,
            PersistedSoftInterruptSource::JarvisUser => Self::JarvisUser,
            PersistedSoftInterruptSource::System => Self::System,
            PersistedSoftInterruptSource::BackgroundTask => Self::BackgroundTask,
            PersistedSoftInterruptSource::PeerMessage => Self::PeerMessage,
            PersistedSoftInterruptSource::FileActivity => Self::FileActivity,
        }
    }
}

impl From<SoftInterruptMessage> for PersistedSoftInterrupt {
    fn from(value: SoftInterruptMessage) -> Self {
        Self {
            content: value.content,
            images: value.images,
            urgent: value.urgent,
            source: value.source.into(),
            client_id: value.client_id,
        }
    }
}

impl From<PersistedSoftInterrupt> for SoftInterruptMessage {
    fn from(value: PersistedSoftInterrupt) -> Self {
        Self {
            content: value.content,
            images: value.images,
            urgent: value.urgent,
            source: value.source.into(),
            client_id: value.client_id,
        }
    }
}

fn dir_path() -> Result<PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("pending-soft-interrupts"))
}

fn path_for_session(session_id: &str) -> Result<PathBuf> {
    Ok(dir_path()?.join(format!("{}.json", session_id)))
}

/// A client-only relay upgrade must not consume or arm a saved prompt.
/// Read just the primary file, without the normal backup recovery path.
pub fn passive_snapshot(session_id: &str) -> Result<Vec<SoftInterruptMessage>> {
    let path = path_for_session(session_id)?;
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(meta) if meta.is_file() => (),
        _ => anyhow::bail!("Invalid saved interrupt file"),
    }
    let saved: Vec<PersistedSoftInterrupt> = serde_json::from_slice(&std::fs::read(path)?)?;
    anyhow::ensure!(
        saved.iter().all(|item| {
            matches!(
                item.source,
                PersistedSoftInterruptSource::BackgroundTask
                    | PersistedSoftInterruptSource::FileActivity
            ) && !item.urgent
                && item.images.is_empty()
                && item.client_id.is_none()
        }),
        "Saved interrupts need review"
    );
    Ok(saved.into_iter().map(Into::into).collect())
}

pub fn load(session_id: &str) -> Result<Vec<SoftInterruptMessage>> {
    let path = path_for_session(session_id)?;
    if !path.exists() {
        return Ok(Vec::new());
    }

    let persisted: Vec<PersistedSoftInterrupt> = crate::storage::read_json(&path)?;
    Ok(persisted
        .into_iter()
        .map(SoftInterruptMessage::from)
        .collect())
}

pub fn take(session_id: &str) -> Result<Vec<SoftInterruptMessage>> {
    let path = path_for_session(session_id)?;
    let loaded = load(session_id)?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    Ok(loaded)
}

pub fn overwrite(session_id: &str, interrupts: &[SoftInterruptMessage]) -> Result<()> {
    let path = path_for_session(session_id)?;
    if interrupts.is_empty() {
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
        return Ok(());
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let persisted: Vec<PersistedSoftInterrupt> =
        interrupts.iter().cloned().map(Into::into).collect();
    crate::storage::write_json_fast(&path, &persisted)
}

pub fn append(session_id: &str, interrupt: SoftInterruptMessage) -> Result<()> {
    let mut current = load(session_id)?;
    validate_peer_capacity(&current, &interrupt)?;
    current.push(interrupt);
    overwrite(session_id, &current)
}

/// Reject newest peer input at capacity; never evict queued work or limit user input.
pub fn validate_peer_capacity(
    pending: &[SoftInterruptMessage],
    incoming: &SoftInterruptMessage,
) -> Result<()> {
    if incoming.source != SoftInterruptSource::PeerMessage {
        return Ok(());
    }
    let mut count = 0;
    let mut bytes = incoming.content.len();
    for message in pending
        .iter()
        .filter(|message| message.source == SoftInterruptSource::PeerMessage)
    {
        count += 1;
        bytes = bytes.saturating_add(message.content.len());
    }
    anyhow::ensure!(
        count < 16 && bytes <= 1024 * 1024,
        "pending MCP peer inbox exceeds 16 messages or 1 MiB"
    );
    Ok(())
}

pub fn clear(session_id: &str) -> Result<()> {
    overwrite(session_id, &[])
}

/// Drop persisted interrupts whose caller id is in `client_ids`, returning the
/// ids that were removed.
pub fn remove_by_client_ids(session_id: &str, client_ids: &[String]) -> Result<Vec<String>> {
    let mut current = load(session_id)?;
    let mut removed = Vec::new();
    current.retain(|message| match &message.client_id {
        Some(id) if client_ids.contains(id) => {
            removed.push(id.clone());
            false
        }
        _ => true,
    });
    if !removed.is_empty() {
        overwrite(session_id, &current)?;
    }
    Ok(removed)
}

#[cfg(test)]
#[path = "soft_interrupt_store_tests.rs"]
mod soft_interrupt_store_tests;
