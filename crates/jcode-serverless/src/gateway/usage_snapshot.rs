//! Read-only admin view. Atomic ledger replacements let observers use pinned files
//! without taking the meter lock, creating directories or reserving time.
use super::*;
use std::{
    path::Path,
    sync::mpsc::{Receiver, TryRecvError, channel},
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TenantEntitlementSnapshot {
    /// Cosmetic account email from `account.json`, recorded at login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default)]
    pub account_created_at_unix_s: Option<u64>,
    pub tenant_id: String,
    pub remaining_seconds: Option<u64>,
    pub limit_seconds: Option<u64>,
    pub plan: Option<String>,
}

#[cfg(unix)]
fn sample(root: &Path, month: u64) -> Result<Vec<TenantEntitlementSnapshot>> {
    use rustix::fs::{Dir, Mode, OFlags, open, openat};
    use std::{io::Read, os::unix::fs::MetadataExt};
    const CAP: u64 = 4096;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let directory = flags | OFlags::DIRECTORY;
    let root = open(root, directory, Mode::empty())?;
    let tenants = openat(root, "tenants", directory, Mode::empty())?;
    let mut out = Vec::new();
    for entry in Dir::read_from(&tenants)?.take(1024).flatten() {
        let Ok(id) = entry.file_name().to_str() else {
            continue;
        };
        if TenantId::remote(id).is_err() {
            continue;
        }
        let Ok(tenant) = openat(&tenants, id, directory, Mode::empty()) else {
            continue;
        };
        let email = openat(
            &tenant,
            "account.json",
            flags | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .ok()
        .map(File::from)
        .filter(|f| f.metadata().is_ok_and(|m| m.is_file() && m.len() <= CAP))
        .and_then(|mut f| {
            let mut raw = Vec::new();
            f.read_to_end(&mut raw).ok()?;
            let v: serde_json::Value = serde_json::from_slice(&raw).ok()?;
            Some(v["email"].as_str()?.trim().to_owned()).filter(|e| !e.is_empty())
        });
        let usage = match openat(tenant, "serverless-usage", directory, Mode::empty()) {
            Ok(fd) => Some(fd),
            Err(rustix::io::Errno::NOENT) => None,
            Err(_) => continue,
        };
        let bytes = |name: &str| -> Result<Option<Vec<u8>>> {
            let Some(dir) = &usage else { return Ok(None) };
            let file = match openat(dir, name, flags | OFlags::NONBLOCK, Mode::empty()) {
                Ok(fd) => File::from(fd),
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let meta = file.metadata()?;
            anyhow::ensure!(
                meta.is_file() && meta.nlink() == 1 && meta.len() <= CAP,
                "invalid accounting file"
            );
            let mut bytes = Vec::new();
            file.take(CAP + 1).read_to_end(&mut bytes)?;
            anyhow::ensure!(bytes.len() as u64 <= CAP, "oversized accounting file");
            Ok(Some(bytes))
        };
        let allowance = bytes("verified_allowance.json").and_then(|b| {
            Ok(b.map(|v| serde_json::from_slice::<VerifiedAllowance>(&v))
                .transpose()?)
        });
        let limit = allowance
            .as_ref()
            .ok()
            .map(|record| effective_limit(id, record.as_ref()));
        let account_created_at_unix_s = allowance
            .as_ref()
            .ok()
            .and_then(|a| a.as_ref()?.account_created_at_unix_s);
        let plan = allowance.ok().flatten().and_then(|a| {
            match (known_plan(a.plan.as_deref()?), a.active) {
                (Some("none"), Some(_)) => Some("free".to_owned()),
                (Some(tier), Some(true)) => Some(tier.to_owned()),
                _ => None,
            }
        });
        let used = bytes("usage.json")
            .and_then(|b| {
                Ok(current_used(
                    &b.map(|v| serde_json::from_slice::<Ledger>(&v))
                        .transpose()?
                        .unwrap_or_default(),
                    month,
                ))
            })
            .ok();
        out.push(TenantEntitlementSnapshot {
            tenant_id: id.to_owned(),
            email,
            limit_seconds: limit.map(|l| l / 1000),
            remaining_seconds: limit.zip(used).map(|(l, u)| l.saturating_sub(u) / 1000),
            plan,
            account_created_at_unix_s,
        });
    }
    out.sort_unstable_by(|a, b| a.tenant_id.cmp(&b.tenant_id));
    Ok(out)
}

#[cfg(not(unix))]
fn sample(_: &Path, _: u64) -> Result<Vec<TenantEntitlementSnapshot>> {
    Ok(Vec::new())
}

#[derive(Default)]
pub(in crate::gateway) struct EntitlementCache {
    month: Option<u64>,
    attempted: Option<Instant>,
    pending: Option<Receiver<(u64, Vec<TenantEntitlementSnapshot>)>>,
    rows: Vec<TenantEntitlementSnapshot>,
}
impl EntitlementCache {
    pub(in crate::gateway) fn get(
        &mut self,
        admin: bool,
        root: &Path,
    ) -> Vec<TenantEntitlementSnapshot> {
        if !admin {
            return Vec::new();
        }
        let Ok(now) = now_ms() else { return Vec::new() };
        let month = month_bounds(now).0;
        if self.month != Some(month) {
            self.rows.clear();
            self.attempted = None;
            self.month = Some(month);
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok((m, rows)) if m == month => self.rows = rows,
                Err(TryRecvError::Empty) => return self.rows.clone(),
                _ => (),
            }
            self.pending = None;
        }
        if self
            .attempted
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            self.attempted = Some(Instant::now());
            let (tx, rx) = channel();
            let root = root.to_owned();
            if std::thread::Builder::new()
                .name("tenant-quota".into())
                .spawn(move || {
                    let _ = tx.send((month, sample(&root, month).unwrap_or_default()));
                })
                .is_ok()
            {
                self.pending = Some(rx)
            }
        }
        self.rows.clone()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn quota_matches_meter_without_mutating_either_month() {
        let root = tempfile::tempdir().unwrap();
        let a =
            crate::TenantStore::for_tenant(root.path(), TenantId::remote("a").unwrap()).unwrap();
        let b = root.path().join("tenants/b");
        fs::create_dir_all(&b).unwrap();
        set_verified_account(&a, Some(360000), "plus", true, Some(123)).unwrap();
        let dir = a.root().join("serverless-usage");
        let path = dir.join("usage.json");
        Store { root: dir.clone() }
            .transaction(0, |s, limit, _| {
                s.used_ms = limit;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            sample(root.path(), 0).unwrap()[0].account_created_at_unix_s,
            Some(123)
        );
        let before = fs::read(&path).unwrap();
        let rows = sample(root.path(), 0).unwrap();
        assert_eq!(
            (
                rows[0].remaining_seconds,
                rows[0].limit_seconds,
                rows[0].plan.as_deref()
            ),
            (Some(0), Some(360000), Some("plus"))
        );
        assert_eq!(
            (rows[1].remaining_seconds, rows[1].plan.as_ref()),
            (Some(180000), None)
        );
        assert_eq!(
            sample(root.path(), month_bounds(0).1).unwrap()[0].remaining_seconds,
            Some(360000)
        );
        assert_eq!(before, fs::read(path).unwrap());
        assert_eq!(fs::read_dir(b).unwrap().count(), 0);
        for (tier, active) in [("pro", false), ("secret-canary", true)] {
            set_verified_account(&a, Some(999999), tier, active, None).unwrap();
            assert!(sample(root.path(), 0).unwrap()[0].plan.is_none());
            assert!(
                !fs::read_to_string(dir.join("verified_allowance.json"))
                    .unwrap()
                    .contains("canary")
            );
        }
        fs::write(
            dir.join("verified_allowance.json"),
            br#"{"limit_seconds":200000}"#,
        )
        .unwrap();
        let legacy = sample(root.path(), 0).unwrap();
        assert_eq!(legacy[0].limit_seconds, Some(200000));
        assert!(legacy[0].plan.is_none());
        fs::write(dir.join("verified_allowance.json"), b"{}").unwrap();
        let bad = sample(root.path(), 0).unwrap();
        assert!(bad[0].limit_seconds.is_none() && bad[0].plan.is_none());
    }
    #[test]
    fn rejects_redirected_files_and_hides_cached_rows_without_admin() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("tenants/a/serverless-usage");
        fs::create_dir_all(&dir).unwrap();
        let other = root.path().join("tenants/b/serverless-usage");
        fs::create_dir_all(&other).unwrap();
        let record = other.join("verified_allowance.json");
        fs::write(
            &record,
            br#"{"limit_seconds":999999,"plan":"pro","active":true}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&record, dir.join("verified_allowance.json")).unwrap();
        let rows = sample(root.path(), 0).unwrap();
        assert!(rows[0].plan.is_none() && rows[0].remaining_seconds.is_none());
        assert_eq!(rows[1].plan.as_deref(), Some("pro"));
        let mut cache = EntitlementCache {
            rows,
            ..Default::default()
        };
        assert!(cache.get(false, root.path()).is_empty());
        assert!(cache.pending.is_none() && cache.attempted.is_none());
    }
}
