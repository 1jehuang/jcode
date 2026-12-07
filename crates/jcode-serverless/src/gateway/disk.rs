//! Directory usage is slower than `df`. Keep scans off the status request path.
use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct DiskProfile {
    pub storage_kib: Option<u64>,
    pub logs_kib: Option<u64>,
    pub runtime_kib: Option<u64>,
}

fn directory_kib(path: &Path) -> Option<u64> {
    let out = jcode_env::command("du")
        .args(["-skx", "--"])
        .arg(path)
        .output()
        .ok()?;
    out.status.success().then_some(())?;
    std::str::from_utf8(&out.stdout)
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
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
            if std::thread::Builder::new()
                .name("disk-profile".into())
                .spawn(move || {
                    let _ = tx.send(DiskProfile {
                        storage_kib: directory_kib(&root),
                        logs_kib: directory_kib(Path::new("/var/log")),
                        runtime_kib: directory_kib(Path::new("/opt/jcode-cloud")),
                    });
                })
                .is_ok()
            {
                self.pending = Some(rx);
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
        assert_eq!(directory_kib(&dir.path().join("missing")), None);
    }
}
