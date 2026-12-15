//! Metadata-only session inventory and scope-checked recovery of active checkpoints.
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Only recover in-flight records whose embedded scope agrees with the
/// directory and filename. This ownership gate also applies off Unix.
pub fn scan_inflight_checkpoints(root: &Path) -> Vec<super::TurnCheckpoint> {
    stored_sessions(root)
        .into_iter()
        .filter_map(|(tenant, id)| {
            if !crate::isolation::valid_remote(tenant.as_bytes()) {
                return None;
            }
            let bytes = match recovery_bytes(root, &tenant, &id) {
                Ok(bytes) => bytes?,
                Err(error) => {
                    super::oplog::log(format!("checkpoint read failed: {:?}", error.kind()));
                    return None;
                }
            };
            let Ok(cp) = serde_json::from_slice::<super::TurnCheckpoint>(&bytes) else {
                super::oplog::log("skipping malformed recovery checkpoint");
                return None;
            };
            (crate::isolation::owns_session(&tenant, &id, &cp.tenant_id, &cp.session_id)
                && cp.can_dispatch())
            .then_some(cp)
        })
        .collect()
}

#[cfg(unix)]
fn recovery_bytes(root: &Path, tenant: &str, id: &str) -> std::io::Result<Option<Vec<u8>>> {
    Ok(checkpoint_bytes(root, tenant, id))
}

// Preserve non-Unix recovery without enabling non-Unix operator backfill.
#[cfg(not(unix))]
fn recovery_bytes(root: &Path, tenant: &str, id: &str) -> std::io::Result<Option<Vec<u8>>> {
    let path = root
        .join("tenants")
        .join(tenant)
        .join("sessions")
        .join(format!("{id}.checkpoint.json"));
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !meta.is_file() || meta.len() > super::MAX_BODY_BYTES as u64 + 65536 {
        return Ok(None);
    }
    fs::read(path).map(Some)
}

/// A stored transcript or checkpoint proves the session existed, not when it closed.
/// Do not open the file: it may contain credentials, prompts, or arbitrary uploaded bytes.
pub(super) fn stored_sessions(root: &Path) -> Vec<(String, String)> {
    let mut ids = BTreeSet::new();
    let tenants = root.join("tenants");
    let mut scan = |tenant: &str, dir: &Path| {
        let Ok(files) = read_real_dir(dir) else {
            return;
        };
        for file in files.flatten() {
            if !file.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let name = file.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(id) = name
                .strip_suffix(".checkpoint.json")
                .or_else(|| name.strip_suffix(".json"))
                && super::valid_session_id(id)
            {
                ids.insert((tenant.to_owned(), id.to_owned()));
            }
        }
    };
    scan("local", &root.join("sessions"));
    if let Ok(entries) = read_real_dir(&tenants) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(tenant) = name.to_str()
                && super::valid_session_id(tenant)
                && entry.file_type().is_ok_and(|t| t.is_dir())
            {
                scan(tenant, &entry.path().join("sessions"));
            }
        }
    }
    ids.into_iter().collect()
}

fn read_real_dir(path: &Path) -> std::io::Result<fs::ReadDir> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    fs::read_dir(path)
}

/// Pin every directory during traversal; checking a pathname and reopening it
/// would allow a swapped ancestor to redirect a tenant's read. Fail closed on
/// platforms without this implementation. Never block opening a swapped FIFO.
#[cfg(unix)]
pub(super) fn checkpoint_bytes(root: &Path, tenant: &str, id: &str) -> Option<Vec<u8>> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    if !super::valid_session_id(tenant) || !super::valid_session_id(id) {
        return None;
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory = flags | OFlags::DIRECTORY;
    let mut dir = open(root, directory, Mode::empty()).ok()?;
    for component in ["tenants", tenant, "sessions"] {
        dir = openat(&dir, component, directory, Mode::empty()).ok()?;
    }
    let fd = openat(
        dir,
        format!("{id}.checkpoint.json"),
        flags | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .ok()?;
    let f = fs::File::from(fd);
    let meta = f.metadata().ok()?;
    let limit = super::MAX_BODY_BYTES as u64 + 65536;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

#[cfg(not(unix))]
pub(super) fn checkpoint_bytes(_: &Path, _: &str, _: &str) -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_deduplicates_by_tenant_without_reading_contents() {
        let root = tempfile::tempdir().unwrap();
        for dir in ["tenants/a/sessions", "tenants/b/sessions", "sessions"] {
            let dir = root.path().join(dir);
            fs::create_dir_all(&dir).unwrap();
            for file in [
                "same.json",
                "same.checkpoint.json",
                "session.json.tmp",
                "bad.name.json",
            ] {
                fs::write(dir.join(file), [0xff]).unwrap();
            }
            fs::create_dir(dir.join("directory.json")).unwrap();
        }
        fs::write(
            root.path().join("tenants/b/sessions/other.checkpoint.json"),
            [],
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(root.path().join("tenants/a"), root.path().join("tenants/c")).unwrap();
            symlink(
                root.path().join("sessions/same.json"),
                root.path().join("sessions/link.json"),
            )
            .unwrap();
        }
        assert_eq!(
            stored_sessions(root.path()),
            [
                ("a", "same"),
                ("b", "other"),
                ("b", "same"),
                ("local", "same")
            ]
            .map(|(t, s)| (t.to_owned(), s.to_owned()))
        );
    }
}
