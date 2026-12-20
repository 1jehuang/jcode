//! Room-local background watches. Only the selector, delivery preference and
//! deadline belong in the tenant journal, never the daemon's await registry.
use super::*;
use crate::todo::await_dependency::now_unix_ms;
use std::collections::BTreeSet;
use tokio_util::task::AbortOnDropHandle;

#[derive(Serialize, Deserialize)]
pub(super) struct Wait {
    // An empty selection follows the whole room, including late joiners. Older
    // journals stored explicit ID arrays, which still deserialize unchanged.
    ids: BTreeSet<String>,
    targets: BTreeSet<String>,
    any: bool,
    wake: bool,
    #[serde(default)]
    deadline_unix_ms: Option<u64>,
    #[serde(skip)]
    timer: Option<AbortOnDropHandle<()>>,
}

impl Wait {
    pub(super) fn new(ids: Vec<String>, targets: Vec<String>, any: bool, wake: bool) -> Self {
        Self {
            ids: ids.into_iter().collect(),
            targets: targets.into_iter().collect(),
            any,
            wake,
            deadline_unix_ms: None,
            timer: None,
        }
    }

    fn same_watch(&self, other: &Self) -> bool {
        self.ids == other.ids && self.targets == other.targets && self.any == other.any
    }

    fn expired(&self, now: u64) -> bool {
        self.deadline_unix_ms
            .is_some_and(|deadline| now >= deadline)
    }

    fn matches(&self, member: &AgentInfo) -> bool {
        member
            .status
            .as_deref()
            .is_some_and(|status| status != "unknown" && self.targets.contains(status))
    }

    fn satisfied(&self, members: &BTreeMap<String, AgentInfo>) -> bool {
        let matches = |id: &String| members.get(id).is_some_and(|m| self.matches(m));
        match (self.ids.is_empty(), self.any) {
            (true, true) => members.values().any(|m| self.matches(m)),
            (true, false) => !members.is_empty() && members.values().all(|m| self.matches(m)),
            (false, true) => self.ids.iter().any(matches),
            (false, false) => self.ids.iter().all(matches),
        }
    }
}

impl Snapshot {
    // A restart fails abandoned workers first. That may satisfy an await for
    // terminal states, but never one specifically asking for successful work.
    pub(super) fn resolve_waits(&mut self, restarting: bool) -> Vec<String> {
        let now = now_unix_ms();
        let mut notices = Vec::new();
        self.waits.retain(|id, wait| {
            let outcome = if wait.expired(now) {
                "timed out"
            } else if wait.satisfied(&self.members) {
                "satisfied"
            } else if restarting {
                "interrupted by gateway restart. Check worker status."
            } else {
                return true;
            };
            if wait.wake {
                notices.push(format!("Swarm wait {id} {outcome}"));
            }
            false
        });
        notices
    }
}

impl Room {
    pub(super) fn resolve_waits(&self, state: &mut State) -> bool {
        let before = state.saved.waits.len();
        for notice in state.saved.resolve_waits(false) {
            self.notify(state, notice);
        }
        before != state.saved.waits.len()
    }

    pub(super) fn await_members(
        self: &Arc<Self>,
        id: u64,
        wait: Wait,
        timeout_secs: Option<u64>,
    ) -> Result<ServerEvent> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("swarm lock poisoned"))?;
        let map = &state.saved.members;
        ensure!(
            wait.ids.iter().all(|key| map.contains_key(key)),
            "unknown worker"
        );
        let members: Vec<_> = map
            .values()
            .filter(|m| wait.ids.is_empty() || wait.ids.contains(&m.session_id))
            .map(|m| AwaitedMemberStatus {
                session_id: m.session_id.clone(),
                friendly_name: m.friendly_name.clone(),
                done: wait.matches(m),
                status: m.status.clone().unwrap_or_else(|| "unknown".into()),
                completion_report: m.latest_completion_report.clone(),
            })
            .collect();
        let completed = members.is_empty() || wait.satisfied(map);
        let (background_started, summary) = if completed {
            (false, "Member status snapshot".to_owned())
        } else {
            let timeout = timeout_secs.unwrap_or(3600).min(3600);
            let delivery = if wait.wake {
                "Idle delivery is on the next turn."
            } else {
                "Wait notices disabled."
            };
            match self.register_wait(&mut state, wait, timeout)? {
                Some(key) => (true, format!("Swarm wait {key} registered. {delivery}")),
                None => (false, "Swarm wait timed out".to_owned()),
            }
        };
        Ok(ServerEvent::CommAwaitMembersResponse {
            id,
            completed,
            members,
            summary,
            background_started,
        })
    }

    fn register_wait(
        self: &Arc<Self>,
        state: &mut State,
        mut wait: Wait,
        timeout: u64,
    ) -> Result<Option<String>> {
        let now = now_unix_ms();
        // A retried request gets the same timer, even at capacity. Only the
        // delivery preference changes. Never extend its original deadline.
        if let Some((key, current)) = state
            .saved
            .waits
            .iter_mut()
            .find(|(_, w)| w.same_watch(&wait))
        {
            let key = key.clone();
            if current.expired(now) {
                self.expire_wait(state, &key)?;
                return Ok(None);
            }
            if current.wake != wait.wake {
                let previous = std::mem::replace(&mut current.wake, wait.wake);
                if let Err(error) = self.save(state) {
                    if let Some(current) = state.saved.waits.get_mut(&key) {
                        current.wake = previous;
                    }
                    return Err(error);
                }
            }
            return Ok(Some(key));
        }
        if timeout == 0 {
            return Ok(None);
        }
        ensure!(state.saved.waits.len() < 32, "too many pending waits");
        let key = uuid::Uuid::new_v4().to_string();
        let timer_key = key.clone();
        let weak = Arc::downgrade(self);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
        wait.deadline_unix_ms = Some(now.saturating_add(timeout * 1000));
        wait.timer = Some(AbortOnDropHandle::new(tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(room) = weak.upgrade() {
                let mut state = room.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(e) = room.expire_wait(&mut state, &timer_key) {
                    crate::logging::warn(&format!("swarm wait persistence failed: {e}"));
                }
            }
        })));
        state.saved.waits.insert(key.clone(), wait);
        if let Err(error) = self.save(state) {
            state.saved.waits.remove(&key);
            return Err(error);
        }
        Ok(Some(key))
    }

    fn expire_wait(&self, state: &mut State, key: &str) -> Result<()> {
        if let Some(wait) = state.saved.waits.remove(key) {
            if wait.wake {
                self.notify(state, format!("Swarm wait {key} timed out"));
            }
            self.save(state)?;
        }
        Ok(())
    }
}
