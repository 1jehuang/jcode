//! The inbox has its own short file lock. Never wait for a turn lease to accept
//! a message. The manifest is published *after* the payload and contains only
//! ordered identities, admission constraints and a bounded receipt history.
use super::*;
use crate::TenantStore;
use std::collections::VecDeque;
use std::fs::{File, TryLockError};

const PENDING: usize = 8;
const QUEUE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Queued,
    Running,
    Committed,
    Failed,
    Blocked,
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Entry {
    pub turn: String,
    pub parent: String,
    pub provider: String,
    pub expires: u64,
    pub inline_html: bool,
    pub cleared_at: Option<u64>,
    bytes: usize,
    digest: String,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    turn: String,
    digest: String,
    state: State,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    tenant: String,
    session: String,
    queue: VecDeque<Entry>,
    recent: VecDeque<Receipt>,
}

impl Manifest {
    fn receipt(&self, turn: &str) -> Option<(&str, State)> {
        if let Some(item) = self.queue.iter().find(|item| item.turn == turn) {
            return Some((&item.digest, State::Queued));
        }
        self.recent
            .iter()
            .find(|r| r.turn == turn)
            .map(|r| (r.digest.as_str(), r.state))
    }
}

/// The per-message owner lock crosses gateway generations. In particular the
/// boot scanner must never take over credentials or work from a draining peer.
pub(super) struct Owner {
    _lock: File,
    pub entry: Entry,
}

pub(super) enum Admission {
    New(Owner),
    Existing(State),
    Conflict,
    Missing,
    Full,
}

#[derive(Clone)]
pub(super) struct Store {
    scoped: TenantStore,
    pub session: String,
}

impl Store {
    pub fn new(scoped: &TenantStore, session: &str) -> Result<Self> {
        ensure!(
            native_id(session) && !scoped.tenant_id().is_local(),
            "invalid inbox"
        );
        Ok(Self {
            scoped: scoped.clone(),
            session: session.to_owned(),
        })
    }

    fn path(&self) -> String {
        format!("native-inbox/{}.json", self.session)
    }

    fn payload(&self, turn: &str) -> String {
        format!("native-inbox/{}/{turn}.prompt", self.session)
    }

    fn lock(&self) -> Result<File> {
        let lock = self
            .scoped
            .scoped_lock_file(format!("native-inbox/{}.lock", self.session))?;
        lock.lock()?;
        Ok(lock)
    }

    fn read(&self) -> Result<Manifest> {
        let tenant = self.scoped.tenant_id().as_key();
        let Some(bytes) = self.scoped.read_optional(self.path())? else {
            return Ok(Manifest {
                tenant: tenant.into(),
                session: self.session.clone(),
                queue: VecDeque::new(),
                recent: VecDeque::new(),
            });
        };
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        ensure!(
            manifest.tenant == tenant
                && manifest.session == self.session
                && manifest.queue.len() <= PENDING
                && manifest.recent.len() <= MAX_ATTEMPTS
                && manifest.queue.iter().all(|e| valid_turn(&e.turn)
                    && uuid(&e.parent)
                    && matches!(e.provider.as_str(), "openai" | "anthropic")
                    && e.bytes <= MAX_BODY_BYTES),
            "invalid inbox manifest"
        );
        Ok(manifest)
    }

    fn write(&self, manifest: &Manifest) -> Result<()> {
        self.scoped
            .replace_scoped(self.path(), &serde_json::to_vec(manifest)?)
    }

    pub fn state(&self, turn: &str) -> Result<Option<State>> {
        Ok(self.read()?.receipt(turn).map(|(_, state)| state))
    }

    pub fn position(&self, turn: &str) -> Result<Option<usize>> {
        Ok(self.read()?.queue.iter().position(|e| e.turn == turn))
    }

    pub fn recover(&self) -> Result<Vec<Owner>> {
        let _guard = self.lock()?;
        let mut owners = Vec::new();
        for entry in self.read()?.queue {
            // A missing payload becomes an empty, locked file, never a
            // reconstructed message. The digest check will fail this entry
            // without stopping recovery of the entire session.
            let file = self.scoped.scoped_lock_file(self.payload(&entry.turn))?;
            match file.try_lock() {
                Ok(()) => owners.push(Owner { _lock: file, entry }),
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        Ok(owners)
    }

    pub fn body(&self, item: &Entry) -> Result<Vec<u8>> {
        use std::io::Read;
        let mut bytes = Vec::new();
        self.scoped
            .scoped_reader(self.payload(&item.turn))?
            .take(item.bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() == item.bytes && digest(&bytes) == item.digest,
            "invalid inbox payload"
        );
        Ok(bytes)
    }

    pub fn enqueue(
        &self,
        ctx: &TenantContext,
        turn: String,
        body: &[u8],
        expires: u64,
        inline_html: bool,
    ) -> Result<Admission> {
        ensure!(
            valid_turn(&turn) && ctx.tenant_id() == self.scoped.tenant_id(),
            "invalid envelope"
        );
        let digest = digest(body);
        // Never create queue files for unrecognized session IDs.
        // Check for the file, not the transcript. The only decode needed is
        // the authoritative one below, after taking the manifest lock.
        if let Err(error) = self
            .scoped
            .scoped_reader(format!("sessions/{}.checkpoint.json", self.session))
        {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Ok(Admission::Missing);
            }
            return Err(error);
        }
        let _guard = self.lock()?;
        let mut index = self.read()?;
        if let Some((existing, state)) = index.receipt(&turn) {
            return Ok(if existing == digest {
                Admission::Existing(state)
            } else {
                Admission::Conflict
            });
        }
        if index.queue.len() == PENDING
            || index.queue.iter().map(|e| e.bytes).sum::<usize>() + body.len() > QUEUE_BYTES
        {
            return Ok(Admission::Full);
        }
        // This is a dependency, not authority to start. The same parent must
        // be committed when admit() repeats the checks under the turn lease.
        let Ok((Some(cp), _)) = prepare_attempt(ctx, &self.session, &turn, false) else {
            return Ok(Admission::Conflict);
        };
        if !phone_provider(&cp) {
            return Ok(Admission::Conflict);
        }
        let parent = match index.queue.back() {
            Some(tail) if tail.provider == cp.provider => Some(tail.turn.as_str()),
            Some(_) => None,
            None if cp.in_flight => pending_turn(&cp),
            None => cp
                .continuity
                .as_ref()
                .filter(|s| s.outcome == Outcome::Committed)
                .map(|s| s.turn_id.as_str()),
        };
        let Some(parent) = parent.filter(|p| uuid(p) && !p.eq_ignore_ascii_case(&turn)) else {
            return Ok(Admission::Conflict);
        };
        let entry = Entry {
            turn,
            digest,
            bytes: body.len(),
            provider: cp.provider.clone(),
            parent: parent.into(),
            expires,
            inline_html,
            cleared_at: None,
        };
        let payload = self.payload(&entry.turn);
        self.scoped.replace_scoped(&payload, body)?;
        let file = self.scoped.scoped_reader(&payload)?;
        file.try_lock()?;
        index.queue.push_back(entry.clone());
        // A failed fsync can leave an uncertain commit. Do not remove its
        // payload or tell the caller a second submission would be safe.
        self.write(&index)?;
        Ok(Admission::New(Owner { _lock: file, entry }))
    }

    pub fn record_clearance(&self, turn: &str, checked: u64) -> Result<()> {
        let _guard = self.lock()?;
        let mut index = self.read()?;
        let entry = index
            .queue
            .iter_mut()
            .find(|e| e.turn == turn)
            .context("inbox entry gone")?;
        entry.cleared_at = Some(checked);
        self.write(&index)
    }

    pub fn finish(&self, turn: &str, state: State) -> Result<()> {
        let _guard = self.lock()?;
        let mut index = self.read()?;
        let item = index.queue.pop_front().context("missing inbox head")?;
        ensure!(item.turn == turn, "not inbox head");
        if index.recent.len() == MAX_ATTEMPTS {
            index.recent.pop_front();
        }
        index.recent.push_back(Receipt {
            turn: item.turn,
            digest: item.digest,
            state,
        });
        self.write(&index)?;
        self.scoped.remove_scoped(self.payload(turn))?;
        Ok(())
    }
}
