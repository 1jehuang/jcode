//! One enrollment, multiple independently authenticated gateway registrations.
//! Never copy a receipt cache, claim a command on a new generation or let a
//! gateway choose where to connect. Only the public front accepts new links.
use super::*;
use futures::{StreamExt, stream::FuturesUnordered};
use tokio::sync::{Mutex, watch};

// A rapid series of rolls must not create unbounded socket/job pools. At the
// limit, wait for one registration to finish rather than evicting a live job.
const LIMIT: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Free,
    Connecting,
    Legacy,
    Front,
    Draining,
}

pub(super) struct Slot {
    states: watch::Sender<[State; LIMIT]>,
    index: usize,
}

// Drop even when Ctrl-C or a removed enrollment cancels the supervisor.
// The RPC tasks may themselves hold references to the cache.
struct Revoke<'a>(&'a receipts::Cache);

impl Drop for Revoke<'_> {
    fn drop(&mut self) {
        self.0.clear();
    }
}

impl Slot {
    #[cfg(test)]
    pub(super) fn test_slot() -> Self {
        Self::reserve(&watch::channel([State::Free; LIMIT]).0).unwrap()
    }

    fn reserve(states: &watch::Sender<[State; LIMIT]>) -> Option<Self> {
        let mut index = None;
        states.send_if_modified(|all| {
            if all
                .iter()
                .any(|s| !matches!(s, State::Free | State::Draining))
            {
                return false;
            }
            index = all.iter().position(|s| *s == State::Free);
            if let Some(i) = index {
                all[i] = State::Connecting;
            }
            index.is_some()
        });
        Some(Self {
            states: states.clone(),
            index: index?,
        })
    }

    pub(super) fn accepted(&self, negotiated: bool) {
        self.states.send_modify(|s| {
            s[self.index] = if negotiated {
                State::Front
            } else {
                State::Legacy
            };
        });
    }

    pub(super) fn negotiated(&self) -> bool {
        matches!(
            self.states.borrow()[self.index],
            State::Front | State::Draining
        )
    }

    pub(super) fn notice(&self, draining: bool) {
        let next = if draining {
            State::Draining
        } else {
            State::Front
        };
        self.states
            .send_if_modified(|s| std::mem::replace(&mut s[self.index], next) != next);
    }

    /// An ordinary transport loss keeps its receipt window. A drained link
    /// must not chase the front, nor should an extra dial race a restored
    /// predecessor when the operator rolls back during an upgrade.
    pub(super) fn retry(&self) -> bool {
        self.states.send_if_modified(|all| {
            if all[self.index] == State::Draining
                || all.iter().enumerate().any(|(i, state)| {
                    i != self.index
                        && matches!(state, State::Front | State::Legacy | State::Connecting)
                })
            {
                return false;
            }
            all[self.index] = State::Connecting;
            true
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.states.send_modify(|s| s[self.index] = State::Free);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_once_per_front_and_never_evict_a_busy_generation() {
        let (states, _) = watch::channel([State::Free; LIMIT]);
        let mut serving = Vec::new();
        for _ in 0..LIMIT {
            let link = Slot::reserve(&states).unwrap();
            assert!(!link.negotiated());
            assert!(Slot::reserve(&states).is_none());
            link.accepted(true);
            assert!(Slot::reserve(&states).is_none());
            link.notice(true);
            link.notice(true);
            assert!(!link.retry());
            serving.push(link);
        }
        assert!(Slot::reserve(&states).is_none());
        serving.pop();
        let new = Slot::reserve(&states).unwrap();
        new.accepted(false);
        assert!(!new.negotiated());
        assert!(new.retry());
        assert!(Slot::reserve(&states).is_none());
        serving[0].notice(false);
        assert!(!new.retry());
        drop(new);
        assert!(Slot::reserve(&states).is_none());
        assert!(serving[0].retry());
        assert!(!serving[0].negotiated());
    }
}

pub(super) async fn supervise<S>(
    template: &Device,
    login: &Login,
    awake: Awake,
    connect: &Mutex<
        impl AsyncFnMut(&Device, SecretString) -> Result<(S, Wire, DeviceLease), http::Failure>,
    >,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (states, mut changes) = watch::channel([State::Free; LIMIT]);
    // No detached serving tasks: logout, suspend and Ctrl-C drop every
    // registration and its enrollment guard together, including in backoff.
    let mut links = FuturesUnordered::new();
    loop {
        if let Some(slot) = Slot::reserve(&states) {
            let device = Device {
                scope: template.scope.clone(),
                name: template.name.clone(),
                workdir: template.workdir.clone(),
                receipts: Default::default(),
                slot: Some(slot),
            };
            links.push(async move {
                let _guard = Revoke(&device.receipts);
                tokio::select! {
                    _ = device.receipts.expire_idle() => bail!("Device receipt expiry stopped"),
                    result = device.connections(login, awake, connect) => result,
                }
            });
        }
        tokio::select! {
            biased;
            Some(result) = links.next() => {
                result?;
                if awake.resumed() {
                    return Ok(());
                }
            }
            _ = changes.changed() => {}
        }
    }
}
