//! Running-turn presence for sessions owned by a cloud host.
//!
//! Local presence comes from `~/.jcode/streaming_pids`. Cloud sessions keep
//! the same markers on their VM, so one bounded SSH read per host reports
//! which turns are running there. Never runs on the render thread.
use super::*;
use std::sync::mpsc::{Receiver, TryRecvError};

const REFRESH_INTERVAL: Duration = Duration::from_secs(10);

/// Lists `<session_id> <marker mtime>` for markers whose owner is alive.
const SCRIPT: &str = r#"d="$HOME/.jcode/streaming_pids"
[ -d "$d" ] || exit 0
for f in "$d"/*; do
  [ -f "$f" ] || continue
  p=$(cat "$f" 2>/dev/null)
  case "$p" in ''|*[!0-9]*) continue ;; esac
  kill -0 "$p" 2>/dev/null || continue
  printf '%s %s\n' "$(basename "$f")" "$(stat -c %Y "$f" 2>/dev/null || echo 0)"
done
"#;

#[derive(Default)]
pub(super) struct CloudPresence {
    /// Running cloud sessions from the last completed poll, by session id.
    pub(super) streaming: HashMap<String, Option<std::time::SystemTime>>,
    pending: Option<Receiver<HashMap<String, Option<std::time::SystemTime>>>>,
    started_at: Option<std::time::Instant>,
}

pub(super) fn parse(output: &str) -> HashMap<String, Option<std::time::SystemTime>> {
    output
        .lines()
        .filter_map(|line| {
            let (id, mtime) = line.trim().split_once(' ')?;
            let valid = !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            valid.then(|| {
                let since = match mtime.trim().parse::<u64>() {
                    Ok(secs) if secs > 0 => {
                        std::time::UNIX_EPOCH.checked_add(Duration::from_secs(secs))
                    }
                    Ok(_) => None,
                    Err(error) => {
                        crate::logging::debug(&format!(
                            "Invalid cloud presence timestamp: {error}"
                        ));
                        None
                    }
                };
                (id.to_string(), since)
            })
        })
        .collect()
}

fn poll_host(host: &str) -> Option<HashMap<String, Option<std::time::SystemTime>>> {
    if host.is_empty() || host.starts_with('-') {
        return None;
    }
    let config = super::preview_result(crate::storage::jcode_dir(), "cloud presence storage")?
        .join("cloud/ssh_config");
    let command = crate::tui::cloud_git::script_command(
        Some(host),
        config.is_file().then_some(config.as_path()),
        ".",
        SCRIPT,
    );
    let runtime = super::preview_result(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build(),
        "cloud presence runtime",
    )?;
    let (status, bytes) = runtime.block_on(crate::tui::cloud_git::bounded_output_for(
        command,
        Duration::from_secs(10),
        64 * 1024,
        crate::tui::cloud_git::WorkspaceOperation::CloudStatus,
    ))?;
    status
        .success()
        .then(|| parse(&String::from_utf8_lossy(&bytes)))
}

impl SessionPicker {
    fn presence_sessions(&self) -> impl Iterator<Item = &SessionInfo> {
        self.all_sessions
            .iter()
            .chain(self.all_orphan_sessions.iter())
            .chain(
                self.all_server_groups
                    .iter()
                    .flat_map(|group| group.sessions.iter()),
            )
    }

    fn cloud_hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> = self
            .presence_sessions()
            .filter(|session| session.server_icon.as_deref() == Some("☁"))
            .filter_map(|session| {
                session
                    .server_name
                    .as_deref()?
                    .strip_prefix("cloud: ")
                    .map(str::to_string)
            })
            .collect();
        hosts.sort();
        hosts.dedup();
        hosts
    }

    /// Collect a finished poll and start the next one when due. Returns true
    /// when the set of running cloud sessions changed. The caller owns the
    /// list rebuild: `maybe_refresh_live_presence` folds this result into its
    /// rebuild decision, so a cloud-only change refreshes every non-Latest
    /// view, not just Active.
    pub(super) fn maybe_refresh_cloud_presence(&mut self) -> bool {
        let mut changed = false;
        if let Some(receiver) = self.cloud_presence.pending.as_ref() {
            match receiver.try_recv() {
                Ok(streaming) => {
                    changed = streaming != self.cloud_presence.streaming;
                    self.cloud_presence.streaming = streaming;
                    self.cloud_presence.pending = None;
                }
                Err(TryRecvError::Disconnected) => self.cloud_presence.pending = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let due = self
            .cloud_presence
            .started_at
            .is_none_or(|at| at.elapsed() >= REFRESH_INTERVAL);
        if self.cloud_presence.pending.is_none() && due {
            let hosts = self.cloud_hosts();
            self.cloud_presence.started_at = Some(std::time::Instant::now());
            if hosts.is_empty() {
                if !self.cloud_presence.streaming.is_empty() {
                    self.cloud_presence.streaming.clear();
                    changed = true;
                }
            } else {
                let (tx, rx) = std::sync::mpsc::channel();
                let spawned = std::thread::Builder::new()
                    .name("jcode-cloud-presence".into())
                    .spawn(move || {
                        let mut all = HashMap::new();
                        for host in hosts {
                            if let Some(found) = poll_host(&host) {
                                all.extend(found);
                            }
                        }
                        if tx.send(all).is_err() {
                            crate::logging::debug("Cloud presence receiver closed");
                        }
                    });
                if spawned.is_ok() {
                    self.cloud_presence.pending = Some(rx);
                }
            }
        }
        if changed {
            self.merge_cloud_presence();
        }
        changed
    }

    /// Overlay remote running turns onto the local presence snapshot.
    pub(super) fn merge_cloud_presence(&mut self) {
        self.live_presence
            .retain(|_, presence| !(presence.pid == 0 && presence.streaming));
        for (session_id, since) in &self.cloud_presence.streaming {
            let is_cloud = self.presence_sessions().any(|session| {
                session.id == *session_id && session.server_icon.as_deref() == Some("☁")
            });
            if !is_cloud {
                continue;
            }
            self.live_presence.insert(
                session_id.clone(),
                crate::session::SessionPresence {
                    session_id: session_id.clone(),
                    pid: 0,
                    streaming: true,
                    streaming_since: *since,
                    internal: false,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_markers_and_rejects_unsafe_ids() {
        let parsed = parse("session_a_1 1700000000\nbad/id 5\nsession_b_2 0\n\n");
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed["session_a_1"],
            Some(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        assert_eq!(parsed["session_b_2"], None);
    }

    #[test]
    fn invalid_cloud_timestamps_keep_presence_without_age() {
        let parsed = parse("session_invalid nope\nsession_overflow 18446744073709551615\n");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed["session_invalid"], None);
        assert_eq!(parsed["session_overflow"], None);
    }

    #[test]
    fn cloud_running_session_shows_running_state() {
        let mut session = make_cloud_session();
        session.id = "session_cloud_1".into();
        let mut picker = SessionPicker::new(vec![session.clone()]);
        picker
            .cloud_presence
            .streaming
            .insert(session.id.clone(), None);
        picker.merge_cloud_presence();
        assert!(picker.session_is_streaming(&session));
        // A local refresh must not drop the remote running state.
        picker.refresh_live_presence();
        assert!(picker.session_is_streaming(&session));
    }

    fn cloud_group(sessions: Vec<SessionInfo>) -> ServerGroup {
        ServerGroup {
            name: "cloud: jcode-cloud".into(),
            icon: "☁".into(),
            version: String::new(),
            git_hash: String::new(),
            is_running: false,
            sessions,
        }
    }

    #[test]
    fn grouped_cloud_sessions_are_polled_and_show_running_in_active_view() {
        let session = make_cloud_session();
        let mut picker =
            SessionPicker::new_grouped(vec![cloud_group(vec![session.clone()])], vec![]);
        assert!(picker.all_sessions.is_empty(), "exercise grouped storage");
        assert_eq!(picker.cloud_hosts(), vec!["jcode-cloud"]);
        let (tx, rx) = std::sync::mpsc::channel();
        picker.cloud_presence.pending = Some(rx);
        picker.cloud_presence.started_at = Some(std::time::Instant::now());
        picker.activate_active_filter();
        assert!(picker.selected_session().is_none());
        // Fresh local snapshot: the live refresh stays throttled and the
        // cloud poll completes on its own, which is the path a running
        // picker takes between the 2s local refresh ticks.
        picker.refresh_live_presence();
        tx.send(HashMap::from([(session.id.clone(), None)]))
            .unwrap();
        assert!(picker.maybe_refresh_live_presence());
        assert!(picker.session_is_streaming(&session));
        assert_eq!(picker.selected_session().unwrap().id, session.id);
        picker.refresh_live_presence();
        assert!(picker.session_is_streaming(&session));

        // A completed remote poll must remove the running badge and Active row.
        let (tx, rx) = std::sync::mpsc::channel();
        picker.cloud_presence.pending = Some(rx);
        picker.cloud_presence.started_at = Some(std::time::Instant::now());
        tx.send(HashMap::new()).unwrap();
        assert!(picker.maybe_refresh_live_presence());
        assert!(!picker.session_is_streaming(&session));
        assert!(picker.selected_session().is_none());
    }

    #[test]
    fn cloud_only_change_rebuilds_non_latest_views_while_local_refresh_throttled() {
        // The throttled path of `maybe_refresh_live_presence` used to drop
        // cloud-only changes on the floor for every view except Active: the
        // poll result had already merged into `live_presence` when the
        // `before` snapshot was taken, so a cloud session that started or
        // finished working kept its stale row (4837465779).
        let session = make_cloud_session();
        let mut picker =
            SessionPicker::new_grouped(vec![cloud_group(vec![session.clone()])], vec![]);
        // Working view: membership is streaming-only, so a cloud session
        // going live must appear without waiting for the local refresh.
        picker.filter_mode = SessionFilterMode::Working;
        picker.rebuild_items();
        assert!(picker.selected_session().is_none());
        // Fresh local snapshot: the local refresh stays throttled, only the
        // cloud poll completes.
        picker.refresh_live_presence();
        let (tx, rx) = std::sync::mpsc::channel();
        picker.cloud_presence.pending = Some(rx);
        picker.cloud_presence.started_at = Some(std::time::Instant::now());
        tx.send(HashMap::from([(session.id.clone(), None)]))
            .unwrap();
        assert!(picker.maybe_refresh_live_presence());
        assert!(picker.session_is_streaming(&session));
        assert_eq!(picker.selected_session().unwrap().id, session.id);

        // The reverse direction: the session's remote turn ends, the row
        // must leave the Working view on the next throttled poll.
        let (tx, rx) = std::sync::mpsc::channel();
        picker.cloud_presence.pending = Some(rx);
        picker.cloud_presence.started_at = Some(std::time::Instant::now());
        tx.send(HashMap::new()).unwrap();
        assert!(picker.maybe_refresh_live_presence());
        assert!(!picker.session_is_streaming(&session));
        assert!(picker.selected_session().is_none());
    }

    #[test]
    fn grouped_picker_orphans_and_reseed_keep_cloud_presence() {
        let session = make_cloud_session();
        let mut picker =
            SessionPicker::new_grouped(vec![cloud_group(vec![])], vec![session.clone()]);
        assert_eq!(picker.cloud_hosts(), vec!["jcode-cloud"]);
        picker
            .cloud_presence
            .streaming
            .insert(session.id.clone(), None);
        picker.merge_cloud_presence();
        assert!(picker.session_is_streaming(&session));
        picker.reseed_grouped(vec![cloud_group(vec![session.clone()])], vec![]);
        assert!(picker.session_is_streaming(&session));
        assert_eq!(picker.cloud_hosts(), vec!["jcode-cloud"]);
    }

    fn make_cloud_session() -> SessionInfo {
        let mut session = super::super::tests::make_session_for_presence("cloud");
        session.server_name = Some("cloud: jcode-cloud".into());
        session.server_icon = Some("☁".into());
        session
    }
}
