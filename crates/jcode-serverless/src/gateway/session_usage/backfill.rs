use super::*;

// A transcript PUT appends `.json` to a dot-free validated ID. Only the gateway
// writes `<id>.checkpoint.json` under tenants/<tenant>/sessions. Do not inspect
// local Jcode home, transcript bodies, or fields such as context or credentials.
#[derive(Deserialize)]
struct HistoricalCheckpoint {
    tenant_id: String,
    session_id: String,
    provider: String,
    prompt: String,
}

impl UsageRecords {
    pub(in crate::gateway) fn backfill(&mut self, root: &Path, stored: &[(String, String)]) {
        for key in stored {
            if self.rows.contains_key(key) {
                continue;
            }
            // Even a transcript without a readable checkpoint predates this counter.
            self.historical_without_record.insert(key.clone());
            let Some(bytes) = super::super::inventory::checkpoint_bytes(root, &key.0, &key.1)
            else {
                continue;
            };
            let Ok(cp) = serde_json::from_slice::<HistoricalCheckpoint>(&bytes) else {
                continue;
            };
            if cp.tenant_id != key.0 || cp.session_id != key.1 {
                continue;
            }
            // Memory only: a rolling startup must never replace a concurrently
            // created durable live record. This scan is not on the poll path.
            self.historical_without_record.remove(key);
            self.rows.insert(
                key.clone(),
                Record {
                    count: None,
                    row: SessionUsageSnapshot {
                        tenant_id: cp.tenant_id,
                        session_id: cp.session_id,
                        last_prompt: preview(&cp.prompt, 160),
                        provider: valid_session_id(&cp.provider).then_some(cp.provider),
                        ..Default::default()
                    },
                },
            );
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::gateway::inventory::{checkpoint_bytes, stored_sessions};
    use std::os::unix::fs::symlink;

    #[test]
    fn historical_import_is_scoped_private_idempotent_and_subordinate_to_live_rows() {
        let root = tempfile::tempdir().unwrap();
        let sessions = root.path().join("tenants/a/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let checkpoint = |id: &str| {
            serde_json::to_vec(&serde_json::json!({
            "tenant_id":"a", "session_id":id, "prompt":"  old\n prompt ", "provider":"openai",
            "context":{"route":{"model":"NOT-RESOLVED"}}, "runtime_version":"forged", "tokens":99,
            "plan_title":"ignored", "updated_at_unix_s":123, "in_flight":false
        })).unwrap()
        };
        for id in ["live", "legacy"] {
            fs::write(
                sessions.join(format!("{id}.checkpoint.json")),
                checkpoint(id),
            )
            .unwrap();
        }
        fs::write(sessions.join("legacy.json"), b"not JSON").unwrap();
        fs::write(sessions.join("upload.json"), checkpoint("upload")).unwrap();
        fs::write(
            sessions.join("mismatch.checkpoint.json"),
            checkpoint("legacy"),
        )
        .unwrap();
        let other = root.path().join("tenants/b/sessions");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("legacy.checkpoint.json"), checkpoint("legacy")).unwrap();
        let mut gateway =
            crate::gateway::metrics::GatewayMetrics::new(String::new(), root.path().into());
        let public = gateway.snapshot(false);
        assert_eq!(public.total_turns, 0);
        assert_eq!(public.session_usage.len(), 2);
        assert!(public.session_usage.iter().all(|r| r.last_prompt.is_none()));
        assert_eq!(
            public
                .closed_sessions
                .iter()
                .filter(|c| c.tenant_id == "a"
                    && c.session_id == "legacy"
                    && c.closed_at_unix_s.is_none())
                .count(),
            1
        );
        fs::write(sessions.join("legacy.checkpoint.json"), b"{}").unwrap();
        assert_eq!(
            gateway.snapshot(true).session_usage[0]
                .last_prompt
                .as_deref(),
            Some("old prompt")
        );
        fs::write(
            sessions.join("legacy.checkpoint.json"),
            checkpoint("legacy"),
        )
        .unwrap();
        let keys = stored_sessions(root.path());
        let mut records = UsageRecords::load(root.path());
        records.submitted("a", "live", "new", None, None, None);
        for _ in 0..2 {
            records.backfill(root.path(), &keys);
        }
        let rows = records.snapshot(true);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            SessionUsageSnapshot {
                tenant_id: "a".into(),
                session_id: "legacy".into(),
                last_prompt: Some("old prompt".into()),
                provider: Some("openai".into()),
                ..Default::default()
            }
        );
        assert_eq!(rows[1].last_prompt.as_deref(), Some("new"));
        assert!(
            records
                .snapshot(false)
                .iter()
                .all(|r| r.last_prompt.is_none())
        );
        assert_eq!(UsageRecords::load(root.path()).snapshot(true).len(), 1);
        assert_eq!(
            rows[1].runtime_version.as_deref(),
            Some(jcode_build_meta::semver())
        );
        records.submitted("a", "legacy", "next", None, None, None);
        records.record(CompletedTurn {
            tenant: "a".into(),
            session: "legacy".into(),
            provider: "openai".into(),
            count: 1,
            usage: Some(TurnUsage {
                response_usage: None,
                execution_env: None,
                execution_env_local: None,
                model: "resolved".into(),
                tokens: Some(8),
                input_tokens: Some(4),
                output_tokens: Some(4),
                api_cost_usd: Some(1.),
            }),
        });
        assert_eq!(records.snapshot(true)[0].tokens, None);
        assert_eq!(records.snapshot(true)[0].prompt_count, None);
        records.submitted("a", "upload", "next", None, None, None);
        assert_eq!(
            UsageRecords::load(root.path())
                .snapshot(true)
                .iter()
                .find(|r| r.session_id == "upload")
                .unwrap()
                .prompt_count,
            None
        );
        assert_eq!(
            UsageRecords::load(root.path()).snapshot(true)[0].prompt_count,
            None
        );
    }

    #[test]
    fn checkpoint_reads_reject_links_special_files_and_oversize() {
        let root = tempfile::tempdir().unwrap();
        let sessions = root.path().join("tenants/a/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let p = sessions.join("s.checkpoint.json");
        let outside = root.path().join("outside");
        fs::write(&outside, b"secret").unwrap();
        symlink(&outside, &p).unwrap();
        let read = || checkpoint_bytes(root.path(), "a", "s");
        assert!(read().is_none());
        fs::remove_file(&p).unwrap();
        fs::hard_link(&outside, &p).unwrap();
        assert!(read().is_none());
        fs::remove_file(&p).unwrap();
        #[cfg(target_os = "linux")]
        {
            rustix::fs::mkfifoat(rustix::fs::CWD, &p, rustix::fs::Mode::RUSR).unwrap();
            assert!(read().is_none());
            fs::remove_file(&p).unwrap();
        }
        fs::File::create(&p)
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        assert!(read().is_none());
        fs::write(&p, b"ok").unwrap();
        assert!(read().is_some());
        for path in [
            &sessions,
            &root.path().join("tenants/a"),
            &root.path().join("tenants"),
        ] {
            let moved = path.with_extension("moved");
            fs::rename(path, &moved).unwrap();
            symlink(&moved, path).unwrap();
            assert!(read().is_none());
            fs::remove_file(path).unwrap();
            fs::rename(&moved, path).unwrap();
        }
    }
}
