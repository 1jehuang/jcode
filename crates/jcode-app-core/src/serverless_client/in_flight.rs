//! Each serverless window can have its own daemon. Only a process that has
//! acquired the same lock and found an uncleared turn ID may request takeover.
//! Never unlink the lock: contenders must always lock the same inode.
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::Path;
use uuid::Uuid;

pub(super) struct Guard(File);

pub(super) fn enter(gateway: &str, session: &str) -> anyhow::Result<Option<Guard>> {
    let name = Sha256::digest(format!("{}\0{session}", gateway.trim_end_matches('/')));
    let directory = crate::storage::runtime_dir().join("jcode-hosted-turns");
    let path = directory.join(format!("{name:x}"));
    match std::fs::create_dir_all(&directory)
        .map_err(TryLockError::Error)
        .and_then(|_| Guard::acquire(&path))
    {
        Ok(guard) => Ok(Some(guard)),
        Err(TryLockError::WouldBlock) => anyhow::bail!(
            "hosted turn outcome unknown: session already has an active turn in another window"
        ),
        Err(TryLockError::Error(error)) => {
            // The gateway still enforces exclusivity. A storage failure is
            // never evidence of a crashed owner.
            crate::logging::warn(&format!("Hosted turn takeover disabled: {error}"));
            Ok(None)
        }
    }
}

impl Guard {
    fn acquire(path: &Path) -> Result<Self, TryLockError> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(path).map_err(TryLockError::Error)?;
        file.try_lock()?;
        Ok(Self(file))
    }

    pub(super) fn record(mut self, id: &str) -> std::io::Result<(Recorded, Option<Uuid>)> {
        let mut bytes = [0; 36];
        let previous = if self.0.metadata()?.len() == bytes.len() as u64 {
            self.0.read_exact(&mut bytes)?;
            match Uuid::try_parse_ascii(&bytes) {
                Ok(id) => Some(id),
                Err(_) => {
                    crate::logging::debug("Ignoring invalid hosted turn marker, takeover disabled");
                    None
                }
            }
        } else {
            None
        };
        self.0.rewind()?;
        self.0.set_len(0)?;
        self.0.write_all(id.as_bytes())?;
        Ok((Recorded(self.0), previous))
    }
}

// Preflight failure leaves the predecessor intact. From submission through
// handoffs and result lookup, only process death should leave the ID behind.
pub(super) struct Recorded(File);

impl Drop for Recorded {
    fn drop(&mut self) {
        if let Err(error) = self.0.set_len(0) {
            crate::logging::warn(&format!("Clearing hosted turn marker: {error}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_abandoned_marker_authorizes_the_exact_predecessor() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("turn");
        let id = Uuid::new_v4();
        let record = || {
            Guard::acquire(&path)
                .unwrap()
                .record(&id.to_string())
                .unwrap()
        };
        let (owner, prior) = record();
        assert_eq!(prior, None);
        assert!(matches!(
            Guard::acquire(&path),
            Err(TryLockError::WouldBlock)
        ));
        drop(owner);
        assert_eq!(record().1, None);
        // A process exit closes its descriptor without running Drop.
        std::fs::write(&path, id.to_string()).unwrap();
        drop(Guard::acquire(&path).unwrap()); // interrupted preflight
        assert_eq!(record().1, Some(id));
        std::fs::write(&path, b"1").unwrap();
        assert_eq!(record().1, None);
        std::fs::write(&path, [b'x'; 36]).unwrap();
        assert_eq!(record().1, None);
    }
}
