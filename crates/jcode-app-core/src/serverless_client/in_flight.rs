//! Each serverless window can have its own daemon. Only a process that has
//! acquired the same lock and found an uncleared turn ID may request takeover.
//! Never unlink the lock: contenders must always lock the same inode.
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::Path;
use uuid::Uuid;

pub(super) struct Guard(File);

/// A failed local reservation precedes submission. It does not identify a
/// window: the same daemon can be observing the original turn on reattach.
/// Keep the legacy stop prefix so older clients also hold this input.
pub const HOSTED_BUSY: &str = "hosted turn outcome unknown: The original serverless turn is still running or being checked. This message was not sent.";

/// The local client no longer has the gateway environment. Carry only the
/// opaque lock identity, never a URL, grant or writable file path.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct HostedTurnKey([u8; 32]);

impl HostedTurnKey {
    fn new(gateway: &str, session: &str) -> Self {
        Self(Sha256::digest(format!("{}\0{session}", gateway.trim_end_matches('/'))).into())
    }

    pub fn for_session(session: &str) -> Self {
        let url = super::optional_serverless_env(super::SERVERLESS_URL_ENV);
        Self::new(
            url.as_deref().unwrap_or(super::DEFAULT_SERVERLESS_URL),
            session,
        )
    }

    fn acquire(&self) -> Result<Guard, TryLockError> {
        let directory = crate::storage::runtime_dir().join("jcode-hosted-turns");
        std::fs::create_dir_all(&directory).map_err(TryLockError::Error)?;
        let name = self
            .0
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        Guard::acquire(&directory.join(name))
    }

    /// Exclude competing windows without recording or taking over a turn.
    /// Unlike hosted submission, local continuation has no gateway arbiter.
    pub fn reserve_local_resume(&self) -> Result<File, TryLockError> {
        self.acquire().map(|guard| guard.0)
    }
}

pub(super) fn enter(gateway: &str, session: &str) -> anyhow::Result<Option<Guard>> {
    match HostedTurnKey::new(gateway, session).acquire() {
        Ok(guard) => Ok(Some(guard)),
        Err(TryLockError::WouldBlock) => anyhow::bail!(HOSTED_BUSY),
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

    // Duplicating an already locked handle retains the very same reservation
    // while the provider task and the agent have different cancellation paths.
    pub(super) fn duplicate(&self) -> std::io::Result<Self> {
        self.0.try_clone().map(Self)
    }

    pub(super) fn previous(&mut self) -> std::io::Result<Option<Uuid>> {
        if self.0.metadata()?.len() == 0 {
            return Ok(None);
        }
        let previous = self.read_marker()?;
        if previous.is_none_or(|id| id.is_nil()) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(previous)
    }

    fn read_marker(&mut self) -> std::io::Result<Option<Uuid>> {
        self.0.rewind()?;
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
        Ok(previous)
    }

    pub(super) fn clear(&self) -> std::io::Result<()> {
        self.0.set_len(0)
    }

    pub(super) fn record(mut self, id: &str) -> std::io::Result<(Recorded, Option<Uuid>)> {
        let previous = self.read_marker()?;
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
    fn local_resume_reserves_the_original_endpoint_without_touching_the_marker() {
        let _lock = crate::storage::lock_test_env();
        let root = tempfile::tempdir().unwrap();
        let _dir = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", root.path());
        let url = "http://127.0.0.1:12345";
        let key = {
            let _endpoint = jcode_env::EnvVarGuard::set(super::super::SERVERLESS_URL_ENV, url);
            HostedTurnKey::for_session("test")
        };
        let owner = enter(url, "test").unwrap().unwrap();
        assert!(matches!(
            key.reserve_local_resume(),
            Err(TryLockError::WouldBlock)
        ));
        let prior = Uuid::new_v4();
        let mut file = owner.0;
        file.write_all(prior.to_string().as_bytes()).unwrap();
        drop(file);
        let local = key.reserve_local_resume().unwrap();
        let error = enter(url, "test").err().expect("competing reservation");
        assert_eq!(error.to_string(), HOSTED_BUSY);
        assert_eq!(
            crate::network_retry::hosted_turn_stop(HOSTED_BUSY),
            Some(crate::network_retry::HostedTurnStop::Unknown)
        );
        assert!(enter(url, "other").is_ok());
        drop(local);
        assert_eq!(
            enter(url, "test")
                .unwrap()
                .unwrap()
                .record(&Uuid::new_v4().to_string())
                .unwrap()
                .1,
            Some(prior)
        );
    }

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
