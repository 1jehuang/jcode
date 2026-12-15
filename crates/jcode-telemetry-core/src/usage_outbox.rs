//! Durable, at-least-once delivery for spend events. The server must deduplicate
//! `(id, event_id)`: a lost HTTP acknowledgement can always cause a replay.
//! No age or capacity eviction is performed. Events rejected beyond the server's
//! replay horizon remain on disk for inspection, not silently counted or dropped.
//! Opt-out deliberately deletes pending reports. A crash before publication,
//! unavailable/full storage, or an unreported provider usage frame can still lose
//! usage. Staging files from interrupted publication are never treated as events.
use super::*;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
#[cfg(not(test))]
use std::path::PathBuf;

const REPLAY_HORIZON_SECONDS: i64 = 7 * 24 * 60 * 60;

fn expired(payload: &Value, now: DateTime<Utc>) -> bool {
    payload["occurred_at"]
        .as_str()
        .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
        .is_some_and(|timestamp| {
            now.signed_duration_since(timestamp) > chrono::Duration::seconds(REPLAY_HORIZON_SECONDS)
        })
}

fn warn_expired() {
    static LAST_WARNING: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST_WARNING
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if last.is_none_or(|time| time.elapsed() >= Duration::from_secs(3600)) {
        logging::warn(
            "expired usage telemetry retained on disk but skipped beyond the 7-day replay horizon",
        );
        *last = Some(Instant::now());
    }
}

#[cfg(not(test))]
fn directory() -> io::Result<PathBuf> {
    storage::jcode_dir()
        .map(|dir| dir.join("telemetry_usage_outbox"))
        .map_err(io::Error::other)
}

pub(super) fn acknowledged(response: reqwest::blocking::Response, payload: &Value) -> bool {
    let accepted = response.status().is_success()
        && response.json::<Value>().ok().is_some_and(|receipt| {
            receipt["durable"] == true
                && receipt["id"].as_str() == payload["id"].as_str()
                && receipt["event_id"].as_str() == payload["event_id"].as_str()
                && receipt["id"].as_str().is_some()
                && receipt["event_id"].as_str().is_some()
        });
    if !accepted {
        logging::warn(
            "usage telemetry acknowledgement missing durable matching receipt; retaining event",
        );
    }
    accepted
}

fn persist(dir: &Path, payload: &Value) -> io::Result<()> {
    let event_id = payload["event_id"]
        .as_str()
        .and_then(|value| uuid::Uuid::parse_str(value).ok())
        .ok_or_else(|| io::Error::other("usage report requires a UUID event_id"))?;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{event_id}.json"));
    // A unique staging file avoids cross-process writers sharing a temporary
    // inode. Only fully synced files become visible to the delivery worker.
    let temporary = dir.join(format!("{}.pending", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(&serde_json::to_vec(payload)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, &path)?;
        sync_directory(dir)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

fn sync_directory(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveryOutcome {
    Delivered,
    /// Permanent event-level rejection (e.g. HTTP 400): retain on disk for
    /// inspection without blocking valid reports behind it.
    Rejected,
    /// Endpoint outage (transport error, timeout, 5xx, 429): stop this pass so
    /// remaining backlog items do not hammer a down endpoint.
    EndpointFailure,
}

fn drain(dir: &Path, mut deliver: impl FnMut(Value) -> DeliveryOutcome) -> io::Result<()> {
    drain_at(dir, Utc::now(), &mut deliver)
}

fn drain_at(
    dir: &Path,
    now: DateTime<Utc>,
    mut deliver: impl FnMut(Value) -> DeliveryOutcome,
) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // Separate from publishing: slow HTTP never holds up a newly recorded event.
    // OS locks release on process death, so another process can replay safely.
    // Delivery holds this across HTTP, so waiters sleep rather than poll.
    let _lease = concurrency::lock_path_blocking(&dir.join("delivery.lock"))?;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        // A damaged file must not starve every other valid usage report.
        let payload: Value = match std::fs::read(&path)
            .map_err(io::Error::other)
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(io::Error::other))
        {
            Ok(payload) => payload,
            Err(error) => {
                logging::warn(&format!("unreadable usage telemetry outbox event: {error}"));
                continue;
            }
        };
        if payload["event"] != "usage_report" {
            continue;
        }
        // Preserve the original bytes for inspection, but do not spend network
        // time retrying records the server can no longer accept.
        if expired(&payload, now) {
            warn_expired();
            continue;
        }
        match deliver(payload) {
            DeliveryOutcome::Delivered => {
                std::fs::remove_file(path)?;
                sync_directory(dir)?;
            }
            DeliveryOutcome::Rejected => {
                // Keep the rejected report on disk for inspection, but continue
                // draining other valid reports in the outbox.
                continue;
            }
            DeliveryOutcome::EndpointFailure => {
                // Stop draining remaining queued files on first endpoint outage so an
                // outage (e.g. HTTP 503) does not hammer the endpoint once per backlog item.
                break;
            }
        }
    }
    Ok(())
}

fn clear(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let _lease = concurrency::lock_path(&dir.join("delivery.lock"))?;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if matches!(
            path.extension().and_then(|value| value.to_str()),
            Some("json" | "pending")
        ) {
            std::fs::remove_file(path)?;
        }
    }
    sync_directory(dir)
}

#[cfg(not(test))]
pub(super) fn clear_pending() {
    if let Ok(dir) = directory()
        && let Err(error) = clear(&dir)
    {
        logging::warn(&format!(
            "could not remove opted-out usage telemetry backlog: {error}"
        ));
    }
}

#[cfg(not(test))]
pub(super) fn wake() {
    static WORKER: OnceLock<Option<SyncSender<()>>> = OnceLock::new();
    let sender = WORKER.get_or_init(|| {
        let (sender, receiver) = sync_channel(1);
        std::thread::Builder::new()
            .name("jcode-usage-outbox".into())
            .spawn(move || {
                let mut consecutive_failures: u32 = 0;
                loop {
                    if !is_enabled() {
                        // Opt-out intentionally deletes unsent telemetry rather
                        // than retaining it for a future opt-in.
                        clear_pending();
                        consecutive_failures = 0;
                    }
                    let mut failed_this_pass = false;
                    if is_enabled()
                        && let Ok(dir) = directory()
                        && let Err(error) = drain(&dir, |payload| {
                            if !is_enabled() {
                                return DeliveryOutcome::EndpointFailure;
                            }
                            match post_payload_with_retry_outcome(payload, ASYNC_SEND_TIMEOUT) {
                                PostOutcome::Delivered => DeliveryOutcome::Delivered,
                                PostOutcome::Rejected => DeliveryOutcome::Rejected,
                                PostOutcome::TransientFailure => {
                                    failed_this_pass = true;
                                    DeliveryOutcome::EndpointFailure
                                }
                            }
                        })
                    {
                        failed_this_pass = true;
                        logging::warn(&format!("usage telemetry outbox replay failed: {error}"));
                    }
                    let wait = if failed_this_pass {
                        consecutive_failures = consecutive_failures.saturating_add(1).min(6);
                        // Exponential backoff on endpoint outage: 60s -> 120s -> 240s -> ... -> 1800s.
                        Duration::from_secs((60u64 << (consecutive_failures - 1)).min(1800))
                    } else {
                        consecutive_failures = 0;
                        Duration::from_secs(60)
                    };
                    // A bounded notification channel cannot lose events: events are
                    // already on disk, and a periodic scan also covers process restarts.
                    // When backing off after an outage, ignore immediate wake signals until
                    // the backoff window expires.
                    if failed_this_pass {
                        std::thread::sleep(wait);
                        while receiver.try_recv().is_ok() {}
                    } else if let Err(std::sync::mpsc::RecvTimeoutError::Disconnected) =
                        receiver.recv_timeout(wait)
                    {
                        break;
                    }
                }
            })
            .ok()?;
        Some(sender)
    });
    if let Some(sender) = sender {
        let _ = sender.try_send(());
    }
}

#[cfg(not(test))]
pub(super) fn has_pending() -> bool {
    is_enabled()
        && directory()
            .ok()
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .is_some_and(|mut entries| {
                entries.any(|entry| {
                    entry.ok().is_some_and(|entry| {
                        entry.path().extension().and_then(|value| value.to_str()) == Some("json")
                    })
                })
            })
}

#[cfg(not(test))]
pub(super) fn enqueue(payload: Value) -> bool {
    match directory().and_then(|dir| persist(&dir, &payload)) {
        Ok(()) => {
            wake();
            true
        }
        Err(error) => {
            // Do not silently downgrade to a volatile queue and pretend the
            // spend signal was safely recorded.
            logging::warn(&format!("could not persist usage telemetry: {error}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> Value {
        serde_json::json!({"event": "usage_report", "event_id": new_event_id(),
            "id": "install", "input_tokens": 10, "total_tokens": 10})
    }

    #[test]
    fn all_usage_versions_use_only_v2_endpoint() {
        for version in [
            Value::Null,
            serde_json::json!(1),
            serde_json::json!(2),
            serde_json::json!(99),
        ] {
            let mut event = payload();
            event["usage_contract_version"] = version;
            assert_eq!(
                telemetry_endpoint(&event),
                "https://telemetry.jcode.sh/v2/usage"
            );
        }
        assert_eq!(
            telemetry_endpoint(&serde_json::json!({"event":"session_start"})),
            TELEMETRY_ENDPOINT
        );
    }

    #[test]
    fn replay_age_boundary_is_strict_and_unknown_dates_are_not_evicted() {
        let now = DateTime::parse_from_rfc3339("2026-10-17T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        for (timestamp, expected) in [
            ("2026-10-10T10:00:00Z", false),
            ("2026-10-10T09:59:59.999Z", true),
            ("2026-10-17T09:59:59Z", false),
            ("2026-10-18T10:00:00Z", false),
            ("not-a-date", false),
        ] {
            assert_eq!(
                expired(&serde_json::json!({"occurred_at": timestamp}), now),
                expected,
                "{timestamp}"
            );
        }
        assert!(!expired(&payload(), now));
    }

    #[test]
    fn expired_reports_remain_byte_identical_while_fresh_reports_drain() {
        let dir = tempfile::tempdir().unwrap();
        let now = DateTime::parse_from_rfc3339("2026-10-17T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut stale = payload();
        stale["occurred_at"] = serde_json::json!("2026-10-01T10:00:00Z");
        let mut fresh = payload();
        fresh["occurred_at"] = serde_json::json!("2026-10-17T10:00:00Z");
        persist(dir.path(), &stale).unwrap();
        persist(dir.path(), &fresh).unwrap();
        let path = dir
            .path()
            .join(format!("{}.json", stale["event_id"].as_str().unwrap()));
        let bytes = std::fs::read(&path).unwrap();
        let mut delivered = Vec::new();
        drain_at(dir.path(), now, |event| {
            delivered.push(event);
            DeliveryOutcome::Delivered
        })
        .unwrap();
        assert_eq!(delivered, vec![fresh]);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        drain_at(dir.path(), now, |_| panic!("expired report retried")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        clear(dir.path()).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn retries_keep_identical_payload_until_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        let event = payload();
        persist(dir.path(), &event).unwrap();
        let mut attempts = Vec::new();
        drain(dir.path(), |value| {
            attempts.push(value);
            DeliveryOutcome::EndpointFailure
        })
        .unwrap();
        // Reconstruct from disk, just as a new process does after a crash.
        drain(dir.path(), |value| {
            attempts.push(value);
            DeliveryOutcome::Delivered
        })
        .unwrap();
        drain(dir.path(), |_| panic!("acknowledged event replayed")).unwrap();
        assert_eq!(attempts, vec![event.clone(), event]);
    }

    #[test]
    fn rejected_report_stays_on_disk_without_blocking_valid_reports() {
        let dir = tempfile::tempdir().unwrap();
        let bad = payload();
        let good = payload();
        let bad_id = bad["event_id"].as_str().unwrap().to_string();
        persist(dir.path(), &bad).unwrap();
        persist(dir.path(), &good).unwrap();
        let mut delivered = Vec::new();
        drain(dir.path(), |value| {
            if value["event_id"].as_str() == Some(bad_id.as_str()) {
                DeliveryOutcome::Rejected
            } else {
                delivered.push(value);
                DeliveryOutcome::Delivered
            }
        })
        .unwrap();
        assert_eq!(delivered, vec![good]);
        assert!(dir.path().join(format!("{bad_id}.json")).exists());
    }

    #[test]
    fn endpoint_failure_stops_remaining_backlog_items_for_this_pass() {
        let dir = tempfile::tempdir().unwrap();
        persist(dir.path(), &payload()).unwrap();
        persist(dir.path(), &payload()).unwrap();
        let mut attempts = 0usize;
        drain(dir.path(), |_| {
            attempts += 1;
            DeliveryOutcome::EndpointFailure
        })
        .unwrap();
        assert_eq!(attempts, 1);
    }

    #[test]
    fn independent_events_survive_and_staging_files_are_not_delivered() {
        let dir = tempfile::tempdir().unwrap();
        let first = payload();
        let second = payload();
        persist(dir.path(), &first).unwrap();
        persist(dir.path(), &second).unwrap();
        std::fs::write(dir.path().join("interrupted.pending"), b"{").unwrap();
        let mut delivered = Vec::new();
        drain(dir.path(), |value| {
            delivered.push(value);
            DeliveryOutcome::Delivered
        })
        .unwrap();
        assert_eq!(delivered.len(), 2);
        assert!(delivered.contains(&first));
        assert!(delivered.contains(&second));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            persist(dir.path(), &first).unwrap();
            let path = dir
                .path()
                .join(format!("{}.json", first["event_id"].as_str().unwrap()));
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn damaged_report_does_not_starve_valid_reports() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("corrupt.json"), b"{").unwrap();
        let event = payload();
        persist(dir.path(), &event).unwrap();
        let mut delivered = Vec::new();
        drain(dir.path(), |value| {
            delivered.push(value);
            DeliveryOutcome::Delivered
        })
        .unwrap();
        assert_eq!(delivered, vec![event]);
        assert!(dir.path().join("corrupt.json").exists());
    }

    #[test]
    fn simultaneous_drainers_do_not_deliver_one_event_twice() {
        let dir = tempfile::tempdir().unwrap();
        persist(dir.path(), &payload()).unwrap();
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    drain(dir.path(), |_| {
                        attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(20));
                        DeliveryOutcome::Delivered
                    })
                    .unwrap();
                });
            }
        });
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn opt_out_deletion_removes_published_and_staged_reports() {
        let dir = tempfile::tempdir().unwrap();
        persist(dir.path(), &payload()).unwrap();
        std::fs::write(dir.path().join("interrupted.pending"), b"{").unwrap();
        clear(dir.path()).unwrap();
        drain(dir.path(), |_| panic!("opted-out report replayed")).unwrap();
        assert!(!dir.path().join("interrupted.pending").exists());
    }

    #[test]
    fn http_receipt_must_be_durable_and_match_both_ids() {
        use std::io::Read;
        fn response(status: &str, body: &str) -> reqwest::blocking::Response {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let wire = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                let _ = stream.read(&mut request).unwrap();
                stream.write_all(wire.as_bytes()).unwrap();
            });
            let response = reqwest::blocking::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("http://{address}/"))
                .timeout(Duration::from_secs(2))
                .send()
                .unwrap();
            server.join().unwrap();
            response
        }
        let event = payload();
        let receipt =
            serde_json::json!({"durable":true,"id":event["id"],"event_id":event["event_id"]});
        assert!(acknowledged(
            response("200 OK", &receipt.to_string()),
            &event
        ));
        for body in [
            "{}".to_string(),
            "not-json".to_string(),
            serde_json::json!({"durable":false,"id":event["id"],"event_id":event["event_id"]})
                .to_string(),
            serde_json::json!({"durable":true,"id":"other","event_id":event["event_id"]})
                .to_string(),
            serde_json::json!({"durable":true,"id":event["id"],"event_id":"other"}).to_string(),
        ] {
            assert!(!acknowledged(response("200 OK", &body), &event));
        }
        assert!(!acknowledged(
            response("503 Unavailable", &receipt.to_string()),
            &event
        ));
        // An old server without /v2/usage must retain the disk record even
        // when its response happens to contain a receipt-shaped body.
        let dir = tempfile::tempdir().unwrap();
        persist(dir.path(), &event).unwrap();
        drain(dir.path(), |value| {
            assert_eq!(telemetry_endpoint(&value), TELEMETRY_USAGE_ENDPOINT);
            if acknowledged(response("404 Not Found", &receipt.to_string()), &value) {
                DeliveryOutcome::Delivered
            } else {
                DeliveryOutcome::EndpointFailure
            }
        })
        .unwrap();
        let mut retained = Vec::new();
        drain(dir.path(), |value| {
            retained.push(value);
            DeliveryOutcome::Delivered
        })
        .unwrap();
        assert_eq!(retained, vec![event]);
    }

    #[test]
    fn unsafe_event_id_never_becomes_a_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut event = payload();
        event["event_id"] = Value::String("../escape".into());
        assert!(persist(dir.path(), &event).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn drain_stops_on_first_delivery_failure_to_avoid_outage_storms() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..3 {
            let p = payload();
            persist(dir.path(), &p).unwrap();
        }
        let mut attempts = 0usize;
        drain(dir.path(), |_| {
            attempts += 1;
            DeliveryOutcome::EndpointFailure
        })
        .unwrap();
        assert_eq!(
            attempts, 1,
            "drain must fail fast after the first delivery failure"
        );
    }
}
