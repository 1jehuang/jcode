//! Last user transport closure, independent of transcript activity and agent lifetime.
//!
//! Runtime markers intentionally do not survive reboot. Attach and close updates
//! are serialized by the server's client-connections lock.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Serialize, Deserialize)]
struct Closure {
    session_id: String,
    closed_at: DateTime<Utc>,
}

fn marker_path(dir: &Path, session_id: &str) -> Option<PathBuf> {
    // Native session IDs use ASCII identifiers. Never allow a session ID to
    // escape the runtime directory, even if it came from a protocol request.
    (!session_id.is_empty()
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then(|| dir.join(format!("{session_id}.json")))
}

fn directory() -> PathBuf {
    crate::storage::runtime_dir().join("recent-window-closures")
}

/// Called only when the final attached transport actually disconnects.
pub fn record_window_closed(session_id: &str) {
    let dir = directory();
    if let Some(path) = marker_path(&dir, session_id) {
        let result = crate::storage::ensure_runtime_dir()
            .map_err(anyhow::Error::from)
            .and_then(|_| crate::storage::ensure_dir(&dir))
            .and_then(|()| {
                crate::storage::write_json_fast(
                    &path,
                    &Closure {
                        session_id: session_id.to_owned(),
                        closed_at: Utc::now(),
                    },
                )
            });
        if let Err(error) = result {
            report_record_failure(&error);
        }
    }
}

static WARNED_REFUSED_RUNTIME_DIR: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Log a failed closure write. A refused runtime dir (loose mode, wrong owner)
/// disables closure markers for good, so say so once at warn level with the
/// fix. Returns true when it warned.
fn report_record_failure(error: &anyhow::Error) -> bool {
    use std::sync::atomic::Ordering;
    let refused = error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
    if refused && !WARNED_REFUSED_RUNTIME_DIR.swap(true, Ordering::Relaxed) {
        crate::logging::warn(&format!(
            "Recently closed windows will not be recovered: {error}. \
             Fix: chmod 700 the directory named by JCODE_RUNTIME_DIR, or unset it."
        ));
        return true;
    }
    crate::logging::debug(&format!("Could not record window closure: {error}"));
    false
}

/// Reattaching invalidates the previous closure, even if no new message is sent.
pub fn clear_window_closed(session_id: &str) {
    if let Some(path) = marker_path(&directory(), session_id)
        && let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logging::debug(&format!("Could not clear window closure: {error}"));
    }
}

fn snapshot(dir: &Path, now: DateTime<Utc>, window: Duration) -> HashMap<String, DateTime<Utc>> {
    if window.is_zero() {
        return HashMap::new();
    }
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            // Old sessions should cost a stat, not an open + JSON parse on
            // every picker refresh. Do not unlink here: the server could
            // replace an expired marker concurrently with a new close.
            if let Some(age) = entry
                .metadata()
                .map_or_else(
                    |error| {
                        crate::logging::debug(&format!(
                            "Skipping unavailable window closure: {error}"
                        ));
                        None
                    },
                    Some,
                )
                .and_then(|metadata| {
                    metadata.modified().map_or_else(
                        |error| {
                            crate::logging::debug(&format!(
                                "Skipping unavailable window closure: {error}"
                            ));
                            None
                        },
                        Some,
                    )
                })
                .and_then(|modified| {
                    modified.elapsed().map_or_else(
                        |error| {
                            crate::logging::debug(&format!(
                                "Skipping unavailable window closure: {error}"
                            ));
                            None
                        },
                        Some,
                    )
                })
                && age > window
            {
                return None;
            }
            let closure: Closure = serde_json::from_slice(
                &std::fs::read(entry.path()).map_or_else(
                    |error| {
                        crate::logging::debug(&format!(
                            "Skipping unavailable window closure: {error}"
                        ));
                        None
                    },
                    Some,
                )?,
            )
            .map_or_else(
                |error| {
                    crate::logging::debug(&format!("Skipping unavailable window closure: {error}"));
                    None
                },
                Some,
            )?;
            let age = now
                .signed_duration_since(closure.closed_at)
                .to_std()
                .map_or_else(
                    |error| {
                        crate::logging::debug(&format!(
                            "Skipping unavailable window closure: {error}"
                        ));
                        None
                    },
                    Some,
                )?;
            (age <= window).then_some((closure.session_id, closure.closed_at))
        })
        .collect()
}

/// Snapshot once per presence refresh, never once per rendered session row.
pub fn recent_window_closures(window: Duration) -> HashMap<String, DateTime<Utc>> {
    snapshot(&directory(), Utc::now(), window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closure_window_uses_real_event_time_and_rejects_future_or_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        for (id, seconds) in [
            ("just_closed", 5),
            ("boundary", 30),
            ("old", 31),
            ("future", -1),
        ] {
            crate::storage::write_json_fast(
                &marker_path(dir.path(), id).unwrap(),
                &Closure {
                    session_id: id.into(),
                    closed_at: now - chrono::Duration::seconds(seconds),
                },
            )
            .unwrap();
        }
        let found = snapshot(dir.path(), now, Duration::from_secs(30));
        assert_eq!(found.len(), 2);
        assert!(found.contains_key("just_closed"));
        assert!(found.contains_key("boundary"));
        assert!(snapshot(dir.path(), now, Duration::ZERO).is_empty());
        assert_eq!(snapshot(dir.path(), now, Duration::from_secs(60)).len(), 3);
        std::fs::write(dir.path().join("bad.json"), "not json").unwrap();
        assert_eq!(snapshot(dir.path(), now, Duration::from_secs(30)).len(), 2);
    }

    #[test]
    fn refused_runtime_dir_warns_once_with_the_fix() {
        let refusal = || {
            anyhow::Error::from(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing runtime dir /x: mode 755 is open to group or others, need 700",
            ))
        };
        assert!(report_record_failure(&refusal()));
        assert!(!report_record_failure(&refusal()));
        let other = anyhow::anyhow!("disk full");
        assert!(!report_record_failure(&other));
    }

    #[test]
    fn identifiers_cannot_escape_runtime_directory() {
        assert!(marker_path(Path::new("/runtime"), "../../session").is_none());
        assert!(marker_path(Path::new("/runtime"), "").is_none());
        assert!(marker_path(Path::new("/runtime"), "session_test-123").is_some());
    }
}
