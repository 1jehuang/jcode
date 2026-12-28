//! A client display can change before, during and between model turns.
use super::*;
use std::{fs, path::Path, sync::mpsc};

/// The optional turn ledger can be much larger than an idle view. Refresh it
/// on a turn boundary, or occasionally for late writes and legacy gateways.
#[derive(PartialEq)]
pub(super) struct LedgerMark {
    started: Option<u64>,
    live: bool,
    completed: usize,
    submitted: Option<u64>,
    error: Option<u64>,
}

impl LedgerMark {
    pub(super) fn new(saved: &Value, info: &SessionInfo) -> Self {
        let usage = info.usage.as_ref();
        Self {
            started: saved["turn_started_at"].as_u64(),
            live: saved["live_progress"].is_object() || info.working,
            completed: saved["turns"].as_array().map_or(0, Vec::len),
            submitted: usage.and_then(|u| u.prompt_count),
            error: usage
                .and_then(|u| u.last_error.as_ref())
                .map(|e| e.at_unix_s),
        }
    }

    pub(super) fn needs_refresh(&self, previous: Option<&(Self, Instant)>) -> bool {
        previous.is_none_or(|(mark, fetched)| {
            self != mark || fetched.elapsed() >= Duration::from_secs(30)
        })
    }
}

pub(super) fn watch(
    update: &Path,
    mut previous: Value,
    stopped: mpsc::Receiver<()>,
    period: Duration,
    mut refresh: impl FnMut() -> Result<Value>,
) {
    let tmp = update.with_extension("tmp");
    while matches!(
        stopped.recv_timeout(period),
        Err(mpsc::RecvTimeoutError::Timeout)
    ) {
        let Ok(next) = refresh() else { continue };
        if !matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            break;
        }
        // A sequence number or second-resolution timestamp can miss a resize,
        // a repeated command, or even a whole short turn between two polls.
        if next == previous {
            continue;
        }
        let Ok(bytes) = serde_json::to_vec(&next) else {
            continue;
        };
        if fs::write(&tmp, bytes)
            .and_then(|_| fs::rename(&tmp, update))
            .is_ok()
        {
            previous = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_serverless::gateway::client_view::{ClientView, Frame};

    #[test]
    fn idle_and_stream_frames_reuse_ledger_but_turn_boundaries_refresh_it() {
        let mut info = SessionInfo::default();
        let idle = json!({"turns":[]});
        let live = json!({"turns":[], "turn_started_at":10,"live_progress":{"seq":1}});
        let before = (LedgerMark::new(&idle, &info), Instant::now());
        let during = (LedgerMark::new(&live, &info), Instant::now());
        assert!(before.0.needs_refresh(None));
        assert!(!before.0.needs_refresh(Some(&before)));
        assert!(during.0.needs_refresh(Some(&before)));
        let mut delta = live;
        delta["live_progress"]["seq"] = json!(2);
        assert!(!LedgerMark::new(&delta, &info).needs_refresh(Some(&during)));
        assert!(before.0.needs_refresh(Some(&during)));
        assert!(LedgerMark::new(&json!({"turns":[{}]}), &info).needs_refresh(Some(&before)));
        info.usage = Some(SessionUsageSnapshot {
            prompt_count: Some(1),
            ..Default::default()
        });
        assert!(LedgerMark::new(&idle, &info).needs_refresh(Some(&before)));
    }

    #[test]
    fn follow_publishes_same_second_display_changes_even_at_the_same_stream_seq_and_after_done() {
        let dir = std::env::temp_dir().join(format!(
            "jcode-follow-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("latest.json");
        let source = ReplaySource::new("t".into(), "s".into());
        let info = SessionInfo {
            attached: true,
            ..Default::default()
        };
        let mut saved = json!({"turns":[],"client_view":ClientView{
            updated_at_unix_s: 10,
            frame: Frame { cols: 80, rows: 24, ..Default::default() },
            ..Default::default()
        }});
        let convert = |v: &Value| source.to_session(v, "test", &info).unwrap();
        let initial = convert(&json!({})); // attached, but no view or transcript yet
        assert_eq!(initial, convert(&json!({})));
        let mut frames = vec![convert(&saved)];
        saved["client_view"]["actions"] = json!([{"at_unix_s":10,"action":{"command":"/help"}}]);
        frames.push(convert(&saved));
        saved["live_progress"] = json!({"seq":1});
        saved["turn_started_at"] = json!(10);
        frames.push(convert(&saved));
        saved["client_view"]["frame"]["cols"] = json!(100);
        frames.push(convert(&saved));
        saved["live_progress"] = Value::Null;
        saved["turns"] = json!([{"prompt":"test", "response":"finished"}]);
        frames.push(convert(&saved));
        saved["client_view"]["frame"]["surface"] = json!("help");
        frames.push(convert(&saved));
        let (stop, stopped) = mpsc::channel();
        let mut i = 0;
        watch(&path, initial.clone(), stopped, Duration::ZERO, || {
            i += 1;
            if i == 1 {
                return Ok(initial.clone());
            }
            if i == 2 {
                anyhow::bail!("temporary transport failure");
            }
            let index = i - 3;
            if index == 0 {
                assert!(!path.exists());
            } else {
                let last: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                assert_eq!(last, frames[index - 1]);
            }
            if index == frames.len() {
                stop.send(()).unwrap();
                return Ok(Value::Null);
            }
            Ok(frames[index].clone())
        });
        assert_eq!(i, frames.len() + 3);
        assert!(!path.with_extension("tmp").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
