//! Directory usage is slower than `df`. Keep scans off the status request path.
use anyhow::{Context, Result};
use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct DiskProfile {
    pub storage_kib: Option<u64>,
    pub logs_kib: Option<u64>,
    pub runtime_kib: Option<u64>,
}

fn directory_kib(path: &Path) -> Result<u64> {
    let out = jcode_env::command("du")
        .args(["-skx", "--"])
        .arg(path)
        .output()
        .context("could not start du")?;
    // du exits 1 when some entries are unreadable (for example root-owned
    // files under a gateway running as an unprivileged user) but still prints
    // the total of what it could read. Treat that as a usable lower bound.
    // Only the size is text. The pathname printed after it need not be UTF-8.
    let size = out
        .stdout
        .split(|b| b.is_ascii_whitespace())
        .next()
        .filter(|s| !s.is_empty());
    let Some(size) = size else {
        anyhow::ensure!(out.status.success(), "du exited with {}", out.status);
        anyhow::bail!("missing du size");
    };
    Ok(std::str::from_utf8(size)?.parse()?)
}

fn sample_kib(label: &str, path: &Path) -> Option<u64> {
    // Not every gateway host has every directory (for example /opt/jcode-cloud).
    if !path.exists() {
        return None;
    }
    match directory_kib(path) {
        Ok(size) => Some(size),
        Err(err) => {
            crate::gateway::oplog::log(format!("gateway {label} disk usage unavailable: {err:#}"));
            None
        }
    }
}

#[derive(Default)]
pub(super) struct DiskCache {
    sample: Option<DiskProfile>,
    attempted: Option<Instant>,
    pending: Option<Receiver<DiskProfile>>,
}

impl DiskCache {
    pub(super) fn get(&mut self, root: &Path) -> Option<DiskProfile> {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(sample) => self.sample = Some(sample),
                Err(TryRecvError::Empty) => return self.sample.clone(),
                Err(TryRecvError::Disconnected) => (),
            }
            self.pending = None;
        }
        if self
            .attempted
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(300))
        {
            self.attempted = Some(Instant::now());
            let root = root.to_owned();
            let (tx, rx) = channel();
            match std::thread::Builder::new()
                .name("disk-profile".into())
                .spawn(move || {
                    // The cache may have been dropped while du was running.
                    drop(tx.send(DiskProfile {
                        storage_kib: sample_kib("storage", &root),
                        logs_kib: sample_kib("logs", Path::new("/var/log")),
                        runtime_kib: sample_kib("runtime", Path::new("/opt/jcode-cloud")),
                    }));
                }) {
                Ok(_) => self.pending = Some(rx),
                Err(err) => {
                    crate::gateway::oplog::log(format!("gateway disk sampler unavailable: {err}"))
                }
            }
        }
        self.sample.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_profile_poll_reuses_sample_without_rescanning() {
        let (tx, rx) = channel();
        let mut cache = DiskCache {
            attempted: Some(Instant::now()),
            pending: Some(rx),
            sample: None,
        };
        let root = Path::new("unused");
        assert!(cache.get(root).is_none());
        tx.send(DiskProfile {
            storage_kib: Some(42),
            ..Default::default()
        })
        .unwrap();
        for _ in 0..3 {
            assert_eq!(cache.get(root).unwrap().storage_kib, Some(42));
            assert!(cache.pending.is_none());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn disk_profile_samples_allocated_space_and_distinguishes_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data"), vec![1; 16384]).unwrap();
        assert!(directory_kib(dir.path()).unwrap() >= 16);
        assert!(directory_kib(&dir.path().join("missing")).is_err());
    }
}
