//! Completed-turn telemetry. Only the executor can supply usage. The compact
//! records live outside tenant storage and status never parses transcript bodies.
mod backfill;
pub(super) mod resolutions;
mod stable_release;
mod status;
use super::valid_session_id;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnUsage {
    /// Final native response only. Never carry it into a handoff or turn totals.
    #[serde(skip)]
    pub response_usage: Option<super::ResponseUsage>,
    /// Executor-only metadata, never serialized in a tenant-facing turn.
    #[serde(skip)]
    pub execution_env: Option<String>,
    #[serde(skip)]
    pub execution_env_local: Option<bool>,
    pub model: String,
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    pub api_cost_usd: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionErrorSnapshot {
    pub message: String,
    pub at_unix_s: u64,
    /// Opaque occurrence, not a fingerprint of the reason. Empty on old gateways.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub occurrence_id: String,
    /// The same session committed a reply after this occurrence. This does
    /// not establish delivery, resolve the bug or make earlier work replayable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub later_reply: bool,
    /// Joined only onto authenticated status copies, never saved with usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<resolutions::ErrorResolution>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionUsageSnapshot {
    pub tenant_id: String,
    pub session_id: String,
    /// Most recent client-facing turn error. Admin only, retained across successes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<SessionErrorSnapshot>,
    /// Last named dispatch target observed online at a successful turn end.
    /// Admin only. Not an attachment inventory or proof a tool ran there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_env: Option<String>,
    /// Whether this target matched the submitting client when observed. Admin only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_env_local: Option<bool>,
    /// Admin-only accepted submissions, including turns that later failed.
    /// None when the complete submission history is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_count: Option<u64>,
    /// Latest accepted submission, independent of completed-turn telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    /// Self-reported by the latest accepted turn. Absent for legacy clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    /// Self-reported submitting client OS, never inferred from the gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    /// Latest fresh official release observed at submission, never inferred later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_version_at_use: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_title: Option<String>,
    /// Provider route from the latest completion or historical checkpoint. Not a resolved model.
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Cumulative measured tokens and API-equivalent cost for completed turns.
    /// A missing measurement anywhere in the session keeps that total unknown.
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    pub api_cost_usd: Option<f64>,
}

#[derive(Debug)]
pub(super) struct CompletedTurn {
    pub tenant: String,
    pub session: String,
    pub provider: String,
    pub count: usize,
    pub usage: Option<TurnUsage>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    // None for historical checkpoints, which do not attest to a turn count.
    count: Option<usize>,
    row: SessionUsageSnapshot,
}

pub(super) struct UsageRecords {
    pub(super) projection: status::Projection,
    historical_without_record: BTreeSet<(String, String)>,
    releases: stable_release::Cache,
    dir: PathBuf,
    rows: BTreeMap<(String, String), Record>,
}
fn record_name(tenant: &str, session: &str) -> String {
    use sha2::{Digest, Sha256};
    // Both validated identifiers can be 128 bytes. A combined literal name
    // would exceed a filesystem component's 255-byte limit.
    format!("{:x}.json", Sha256::digest(format!("{tenant}:{session}")))
}

/// UTF-8 byte cap. Never split a scalar or emit leading/trailing separators.
pub(super) fn preview(input: &str, max: usize) -> Option<String> {
    use unicode_general_category::{GeneralCategory, get_general_category};
    let mut out = String::new();
    let mut separator = false;
    for c in input.chars() {
        if c.is_whitespace() || c.is_control() || get_general_category(c) == GeneralCategory::Format
        {
            separator = !out.is_empty();
            continue;
        }
        // Look past the cutoff so clipping never exposes the first few bytes
        // of a credential. Keep work bounded under the live metrics lock.
        if out.len() + usize::from(separator) + c.len_utf8() > max + 32 {
            break;
        }
        if separator {
            out.push(' ');
            separator = false;
        }
        out.push(c);
    }
    let mut out = jcode_provider_metadata::redact_key_tokens(&out).into_owned();
    out.truncate(out.floor_char_boundary(max));
    if out.ends_with(' ') {
        out.pop();
    }
    (!out.is_empty()).then_some(out)
}

// A single gateway-owned metadata file, never a transcript. Startup and
// live refresh must enforce the same scope and preview redaction rules.
fn read_record_bytes(dir: &Path, name: &str) -> std::io::Result<Vec<u8>> {
    use std::io::ErrorKind::InvalidData;

    const LIMIT: u64 = 64 * 1024;
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open, openat};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let parent = open(dir, flags | OFlags::DIRECTORY, Mode::empty())?;
        let fd = openat(&parent, name, flags | OFlags::NONBLOCK, Mode::empty())?;
        fs::File::from(fd)
    };
    #[cfg(not(unix))]
    let file = {
        let path = dir.join(name);
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(InvalidData.into());
        }
        fs::File::open(path)?
    };
    let meta = file.metadata()?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return Err(InvalidData.into());
    }
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(InvalidData.into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize + 1);
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(InvalidData.into());
    }
    Ok(bytes)
}

fn read_record(dir: &Path, name: &str) -> Option<Record> {
    // Telemetry is optional. Only a complete, validated record can replace
    // the in-memory row or confirm an error occurrence for a resolution.
    let Ok(bytes) = read_record_bytes(dir, name) else {
        return None;
    };
    let Ok(mut record) = serde_json::from_slice::<Record>(&bytes) else {
        return None;
    };
    let row = &mut record.row;
    if !valid_session_id(&row.tenant_id)
        || !valid_session_id(&row.session_id)
        || name != record_name(&row.tenant_id, &row.session_id)
    {
        return None;
    }
    row.last_prompt = row.last_prompt.as_deref().and_then(|s| preview(s, 160));
    row.plan_title = row.plan_title.as_deref().and_then(|s| preview(s, 256));
    if let Some(error) = &mut row.last_error {
        error.message = jcode_provider_metadata::redact_key_tokens(&error.message).into_owned();
        error.resolution = None;
        if error.occurrence_id.is_empty() {
            // Stable across reloads and rolling generations, without rewriting
            // legacy files or confusing two tenants with the same session ID.
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(format!("{name}:{}:{}", error.at_unix_s, error.message));
            error.occurrence_id = hex::encode(&digest[..16]);
        }
    }
    Some(record)
}

impl UsageRecords {
    pub(super) fn load(root: &Path) -> Self {
        let dir = root.join("gateway-session-usage");
        let projection = status::Projection::new(&dir);
        let mut rows = BTreeMap::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_file())
                    || entry.path().extension().is_none_or(|e| e != "json")
                {
                    continue;
                }
                let Some(record) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| read_record(&dir, n))
                else {
                    continue;
                };
                let row = &record.row;
                rows.insert((row.tenant_id.clone(), row.session_id.clone()), record);
            }
        }
        Self {
            projection,
            historical_without_record: BTreeSet::new(),
            dir,
            rows,
            releases: Default::default(),
        }
    }
    pub(super) fn start_release_refresh(&self) {
        self.releases.start();
    }

    pub(super) fn tracked(&self, tenant: &str, session: &str) -> bool {
        self.rows.contains_key(&(tenant.into(), session.into()))
            || fs::symlink_metadata(self.dir.join(record_name(tenant, session)))
                .is_ok_and(|m| m.is_file())
    }

    /// Under the session lease, another generation may have accepted a new
    /// prompt, completed a turn or served an error since this process started.
    /// A continuation must inherit the original submission, never count it again.
    pub(super) fn refresh(&mut self, tenant: &str, session: &str) {
        let name = record_name(tenant, session);
        if let Some(record) = read_record(&self.dir, &name)
            && record.row.tenant_id == tenant
            && record.row.session_id == session
        {
            let key = (tenant.to_owned(), session.to_owned());
            self.projection.unsaved.remove(&name);
            self.historical_without_record.remove(&key);
            self.rows.insert(key, record);
        }
    }

    pub(super) fn snapshot(&self, authenticated_admin: bool) -> Vec<SessionUsageSnapshot> {
        self.rows
            .values()
            .map(|r| {
                let mut row = r.row.clone();
                if !authenticated_admin {
                    row.last_error = None;
                    row.last_prompt = None;
                    row.prompt_count = None;
                    row.execution_env = None;
                    row.execution_env_local = None;
                    row.plan_title = None;
                }
                row
            })
            .collect()
    }
    pub(super) fn submitted(
        &mut self,
        tenant: &str,
        session: &str,
        prompt: &str,
        client_version: Option<&str>,
        client_os: Option<&str>,
        plan_title: Option<&str>,
    ) {
        let key = (tenant.to_owned(), session.to_owned());
        let mut record = self.rows.remove(&key).unwrap_or_else(|| Record {
            count: Some(0),
            row: SessionUsageSnapshot {
                tenant_id: tenant.into(),
                session_id: session.into(),
                prompt_count: (!self.historical_without_record.remove(&key)).then_some(0),
                last_prompt: None,
                last_error: None,
                execution_env: None,
                execution_env_local: None,
                runtime_version: None,
                stable_version_at_use: None,
                plan_title: None,
                client_version: None,
                client_os: None,
                provider: None,
                model: None,
                tokens: None,
                input_tokens: None,
                output_tokens: None,
                api_cost_usd: None,
            },
        });
        record.row.prompt_count = record.row.prompt_count.and_then(|n| n.checked_add(1));
        record.row.last_prompt = preview(prompt, 160);
        record.row.stable_version_at_use = self.releases.known(std::time::Instant::now());
        record.row.runtime_version = Some(jcode_build_meta::semver().to_owned());
        record.row.plan_title = plan_title.and_then(|s| preview(s, 256));
        record.row.client_os = client_os.map(str::to_owned);
        record.row.client_version = client_version.map(str::to_owned);
        self.store(key, record);
    }
    pub(super) fn served_error(&mut self, tenant: &str, session: &str, status: &str, detail: &str) {
        let key = (tenant.to_owned(), session.to_owned());
        // Rejected submissions must not allocate durable rows for arbitrary session IDs.
        let Some(mut record) = self.rows.remove(&key) else {
            return;
        };
        let code = status.split_whitespace().next().unwrap_or(status);
        record.row.last_error = Some(SessionErrorSnapshot {
            message: preview(&format!("{code}: {detail}"), 600).unwrap_or_else(|| status.into()),
            at_unix_s: super::now_unix_s(),
            occurrence_id: uuid::Uuid::new_v4().simple().to_string(),
            later_reply: false,
            resolution: None,
        });
        self.store(key, record);
    }
    pub(super) fn record(&mut self, turn: CompletedTurn) {
        if !valid_session_id(&turn.tenant) || !valid_session_id(&turn.session) {
            return;
        }
        let key = (turn.tenant.clone(), turn.session.clone());
        let previous = self.rows.get(&key);
        let (tokens, input, output, cost) = match previous {
            None if turn.count == 1 => (Some(0u64), Some(0u64), Some(0u64), Some(0.0)),
            Some(p) if p.count == Some(0) && turn.count == 1 => {
                (Some(0), Some(0), Some(0), Some(0.0))
            }
            Some(p) if p.count.and_then(|n| n.checked_add(1)) == Some(turn.count) => (
                p.row.tokens,
                p.row.input_tokens,
                p.row.output_tokens,
                p.row.api_cost_usd,
            ),
            _ => (None, None, None, None), // Legacy history or missing observations.
        };
        let usage = turn.usage.as_ref();
        let (execution_env, execution_env_local) = usage
            .and_then(|u| {
                let env = u.execution_env.clone()?;
                // A turn submitted without a client identity cannot prove
                // locality; keep what earlier turns on the same env proved.
                let local = u.execution_env_local.or_else(|| {
                    let row = &previous?.row;
                    (row.execution_env.as_deref() == Some(env.as_str()))
                        .then_some(row.execution_env_local)
                        .flatten()
                });
                Some((env, local))
            })
            .or_else(|| {
                let row = &previous?.row;
                Some((row.execution_env.clone()?, row.execution_env_local))
            })
            .map_or((None, None), |(env, local)| (Some(env), local));
        let row = SessionUsageSnapshot {
            prompt_count: previous.and_then(|p| p.row.prompt_count),
            execution_env,
            execution_env_local,
            stable_version_at_use: previous.and_then(|p| p.row.stable_version_at_use.clone()),
            runtime_version: previous.and_then(|p| p.row.runtime_version.clone()),
            plan_title: previous.and_then(|p| p.row.plan_title.clone()),
            client_os: previous.and_then(|p| p.row.client_os.clone()),
            client_version: previous.and_then(|p| p.row.client_version.clone()),
            // record() is reached only after the transcript and commit seal
            // are durable. A submission, prompt count, or age is not proof.
            last_error: previous.and_then(|p| {
                let mut error = p.row.last_error.clone()?;
                error.later_reply = true;
                Some(error)
            }),
            last_prompt: previous.and_then(|p| p.row.last_prompt.clone()),
            tenant_id: turn.tenant,
            session_id: turn.session,
            provider: Some(turn.provider).filter(|s| !s.is_empty()),
            model: usage.map(|u| u.model.clone()).filter(|s| !s.is_empty()),
            tokens: tokens
                .zip(usage.and_then(|u| u.tokens))
                .and_then(|(a, b)| a.checked_add(b)),
            input_tokens: input.and_then(|n| n.checked_add(usage?.input_tokens?)),
            output_tokens: output.and_then(|n| n.checked_add(usage?.output_tokens?)),
            api_cost_usd: cost
                .zip(usage.and_then(|u| u.api_cost_usd).filter(|n| *n >= 0.0))
                .map(|(a, b)| a + b)
                .filter(|n| n.is_finite()),
        };
        let record = Record {
            count: Some(turn.count),
            row,
        };
        self.store(key, record);
    }
    fn store(&mut self, key: (String, String), record: Record) {
        let name = record_name(&key.0, &key.1);
        let persist = || -> anyhow::Result<()> {
            fs::create_dir_all(&self.dir)?;
            let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
            serde_json::to_writer(&mut file, &record)?;
            file.as_file().sync_all()?;
            file.persist(self.dir.join(&name))?;
            Ok(())
        };
        if let Err(e) = persist() {
            self.projection.unsaved.insert(name);
            crate::gateway::oplog::log(format!("gateway session usage write failed: {e:#}"));
        } else {
            self.projection.unsaved.remove(&name);
        }
        self.rows.insert(key, record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_refresh_is_scoped_and_preserves_unknown_history() {
        let root = tempfile::tempdir().unwrap();
        let mut receiver = UsageRecords::load(root.path());
        let mut owner = UsageRecords::load(root.path());
        let key = ("a".to_string(), "same".to_string());
        receiver.historical_without_record.insert(key.clone());
        receiver.refresh("a", "same");
        assert!(receiver.historical_without_record.contains(&key));
        owner.submitted("b", "same", "other tenant", None, None, None);
        let a = owner.dir.join(record_name("a", "same"));
        let b = owner.dir.join(record_name("b", "same"));
        fs::copy(&b, &a).unwrap();
        receiver.refresh("a", "same");
        assert!(receiver.snapshot(true).is_empty());
        owner.submitted("a", "same", "first", None, None, None);
        receiver.refresh("a", "same");
        assert!(!receiver.historical_without_record.contains(&key));
        let rows = receiver.snapshot(true);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].last_prompt.as_deref(), Some("first"));
        let bytes = fs::read_to_string(&a).unwrap();
        fs::write(&a, bytes.replace("first", "hf_0123456789abcdefghijklmnop")).unwrap();
        receiver.refresh("a", "same");
        assert_eq!(
            receiver.snapshot(true)[0].last_prompt.as_deref(),
            Some("hf_[redacted]")
        );
        assert!(receiver.snapshot(false)[0].last_prompt.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn rolling_refresh_rejects_links_and_oversized_records() {
        let root = tempfile::tempdir().unwrap();
        let mut owner = UsageRecords::load(root.path());
        owner.submitted("a", "same", "original", None, None, None);
        let file = owner.dir.join(record_name("a", "same"));
        let other = root.path().join("other");
        fs::rename(&file, &other).unwrap();
        let mut receiver = UsageRecords::load(root.path());
        std::os::unix::fs::symlink(&other, &file).unwrap();
        receiver.refresh("a", "same");
        assert!(receiver.snapshot(true).is_empty());
        fs::remove_file(&file).unwrap();
        fs::hard_link(&other, &file).unwrap();
        receiver.refresh("a", "same");
        assert!(receiver.snapshot(true).is_empty());
        fs::remove_file(&file).unwrap();
        fs::write(
            &file,
            fs::read_to_string(&other).unwrap() + &" ".repeat(65536),
        )
        .unwrap();
        receiver.refresh("a", "same");
        assert!(receiver.snapshot(true).is_empty());
    }

    #[test]
    fn key_previews_are_masked_before_clipping_and_on_legacy_load() {
        let key = "hf_0123456789abcdefghijklmnop";
        let cropped = preview(&format!("hello {key}"), 12).unwrap();
        assert_eq!(cropped, "hello hf_[re");
        let root = tempfile::tempdir().unwrap();
        let mut records = UsageRecords::load(root.path());
        records.submitted("a", "s", key, None, None, Some(key));
        let file = records.dir.join(record_name("a", "s"));
        let saved = fs::read_to_string(&file).unwrap();
        assert!(!saved.contains(key));
        fs::write(&file, saved.replace("hf_[redacted]", key)).unwrap();
        let rows = UsageRecords::load(root.path()).snapshot(true);
        assert_eq!(rows[0].last_prompt.as_deref(), Some("hf_[redacted]"));
        assert_eq!(rows[0].plan_title.as_deref(), Some("hf_[redacted]"));
    }

    #[test]
    fn previews_are_scoped_bounded_and_visible_before_completion() {
        let legacy: SessionUsageSnapshot =
            serde_json::from_str(r#"{"tenant_id":"a","session_id":"s"}"#).unwrap();
        assert_eq!((legacy.input_tokens, legacy.output_tokens), (None, None));
        assert_eq!(legacy.last_prompt, None);
        assert_eq!(legacy.prompt_count, None);
        assert_eq!(legacy.client_version, None);
        assert_eq!(legacy.client_os, None);
        assert_eq!((legacy.plan_title, legacy.runtime_version), (None, None));
        let dir = tempfile::tempdir().unwrap();
        let mut records = UsageRecords::load(dir.path());
        records.submitted(
            "a",
            "s",
            "  one\n\r\t\u{202e}\u{2069}two\u{2028}three\x1b ",
            Some("1.2.3"),
            Some("macos"),
            Some(&format!("  {}\n😀", "字".repeat(85))),
        );
        records.submitted(
            "b",
            "s",
            &format!("{}😀", "字".repeat(53)),
            None,
            None,
            None,
        );
        let rows = UsageRecords::load(dir.path()).snapshot(true);
        assert_eq!(rows[0].last_prompt.as_deref(), Some("one two three"));
        assert_eq!(rows[0].tokens, None);
        assert_eq!(rows[0].prompt_count, Some(1));
        assert_eq!(rows[1].prompt_count, Some(1));
        assert_eq!(rows[0].client_os.as_deref(), Some("macos"));
        assert_eq!(rows[0].plan_title, Some("字".repeat(85)));
        assert_eq!(
            rows[0].runtime_version,
            Some(jcode_build_meta::semver().to_owned())
        );
        assert_eq!(records.snapshot(false)[0].plan_title, None);
        assert_eq!(rows[0].client_version.as_deref(), Some("1.2.3"));
        assert_eq!(rows[1].client_version, None);
        assert_eq!(rows[1].last_prompt, Some("字".repeat(53)));
        let mut records = UsageRecords::load(dir.path());
        records.submitted("a", "s", "\u{200f}\n", None, None, None);
        assert_eq!(
            UsageRecords::load(dir.path()).snapshot(true)[0].client_os,
            None
        );
        assert_eq!(
            UsageRecords::load(dir.path()).snapshot(true)[0].client_version,
            None
        );
        assert_eq!(records.snapshot(true)[1].prompt_count, Some(1));
        assert!(
            serde_json::to_value(&records.snapshot(false)[0])
                .unwrap()
                .get("prompt_count")
                .is_none()
        );
        assert_eq!(
            UsageRecords::load(dir.path()).snapshot(true)[0].prompt_count,
            Some(2)
        );
        assert_eq!(records.snapshot(true)[0].last_prompt, None);
        assert_eq!(records.snapshot(true)[0].plan_title, None);
    }
    #[test]
    fn a_later_reply_marks_only_its_own_previous_error_without_resolving_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = UsageRecords::load(dir.path());
        for tenant in ["a", "b"] {
            rows.submitted(tenant, "same", "first", None, None, None);
            rows.served_error(tenant, "same", "502 Bad Gateway", "lost");
            rows.submitted(tenant, "same", "second", None, None, None);
        }
        let initial = rows.snapshot(true);
        let before = initial[0].last_error.as_ref().unwrap();
        assert!(!before.later_reply);
        assert!(
            serde_json::to_value(before)
                .unwrap()
                .get("later_reply")
                .is_none()
        );
        rows.record(CompletedTurn {
            tenant: "a".into(),
            session: "same".into(),
            provider: "openai".into(),
            count: 1,
            usage: None,
        });
        let mut restarted = UsageRecords::load(dir.path());
        let saved = restarted.snapshot(true);
        let after = saved[0].last_error.as_ref().unwrap();
        assert!(after.later_reply);
        assert!(after.resolution.is_none());
        assert_eq!(after.occurrence_id, before.occurrence_id);
        assert_eq!(saved[1], initial[1]);
        assert!(
            restarted
                .snapshot(false)
                .iter()
                .all(|row| row.last_error.is_none())
        );
        restarted.served_error("a", "same", "502 Bad Gateway", "lost");
        let repeat = restarted.snapshot(true).remove(0).last_error.unwrap();
        assert!(!repeat.later_reply);
        assert_ne!(repeat.occurrence_id, after.occurrence_id);
    }

    #[test]
    fn scoped_totals_survive_restart_and_missing_data_is_not_zero() {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = UsageRecords::load(dir.path());
        let turn = |tenant: &str, count, tokens, api_cost_usd| CompletedTurn {
            tenant: tenant.into(),
            session: "same".into(),
            provider: "anthropic".into(),
            count,
            usage: Some(TurnUsage {
                response_usage: None,
                execution_env: (tenant == "a" && count == 1).then(|| "station".into()),
                execution_env_local: Some(count == 1),
                model: "model".into(),
                tokens,
                input_tokens: Some(u64::MAX),
                output_tokens: Some(0),
                api_cost_usd,
            }),
        };
        rows.record(turn("a", 1, Some(10), Some(0.1)));
        rows.served_error("a", "same", "502 Bad Gateway", "earlier");
        rows.served_error("a", "same", "409 Conflict", "latest");
        rows.record(turn("b", 1, Some(0), Some(0.0)));
        rows.record(turn("c", 2, Some(1), Some(0.1)));
        let mut restored = UsageRecords::load(dir.path());
        restored.record(turn("a", 2, Some(2), None));
        assert_eq!(
            restored.snapshot(true)[0]
                .last_error
                .as_ref()
                .unwrap()
                .message,
            "409: latest"
        );
        assert!(restored.snapshot(true)[1].last_error.is_none());
        assert_eq!(
            restored.snapshot(true)[0].execution_env.as_deref(),
            Some("station")
        );
        assert_eq!(restored.snapshot(true)[1].execution_env, None);
        assert_eq!(restored.snapshot(true)[0].execution_env_local, Some(true));
        assert_eq!(restored.snapshot(true)[1].execution_env_local, None);
        let rows = restored.snapshot(false);
        assert!(
            serde_json::to_value(&rows[0])
                .unwrap()
                .get("execution_env_local")
                .is_none()
        );
        let mut changed = turn("a", 3, None, None);
        let usage = changed.usage.as_mut().unwrap();
        usage.execution_env = Some("different".into());
        usage.execution_env_local = None;
        restored.record(changed);
        let row = &restored.snapshot(true)[0];
        assert_eq!(row.execution_env.as_deref(), Some("different"));
        assert_eq!(row.execution_env_local, None);
        assert_eq!(rows[0].execution_env, None);
        assert_eq!(
            (rows[0].input_tokens, rows[0].output_tokens),
            (None, Some(0))
        );
        assert_eq!((rows[2].input_tokens, rows[2].output_tokens), (None, None));
        assert_eq!((rows[0].tokens, rows[0].api_cost_usd), (Some(12), None));
        assert_eq!((rows[1].tokens, rows[1].api_cost_usd), (Some(0), Some(0.0)));
        assert_eq!((rows[2].tokens, rows[2].api_cost_usd), (None, None));
    }
}
