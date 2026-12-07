//! Monotonic, tenant-scoped idle clocks. Turn admission and the socket shutdown
//! decision share one lock. No transcript or checkpoint is touched here.
use super::*;

type Key = (String, String);
type Sessions = Arc<StdMutex<HashMap<Key, Activity>>>;
struct Activity {
    users: usize,
    turns: usize,
    since: Instant,
}

#[derive(Clone, Default)]
pub(super) struct Policy {
    timeout: Option<Duration>,
    sessions: Sessions,
}
impl Policy {
    pub fn parse(value: Option<String>) -> Result<Self> {
        let seconds = value
            .map(|v| v.parse::<u32>())
            .transpose()
            .map_err(|_| {
                anyhow::anyhow!("JCODE_SERVERLESS_IDLE_CLOSE_SECS must be a nonnegative integer")
            })?
            .unwrap_or(0);
        Ok(Self {
            timeout: (seconds != 0).then(|| Duration::from_secs(seconds.into())),
            ..Self::default()
        })
    }
    pub fn track(&self, tenant: &str, session: &str, turn: bool) -> Option<Lease> {
        let timeout = self.timeout?;
        let key = (tenant.to_owned(), session.to_owned());
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let entry = sessions.entry(key.clone()).or_insert_with(|| Activity {
            users: 0,
            turns: 0,
            since: Instant::now(),
        });
        entry.users += 1;
        entry.turns += usize::from(turn);
        entry.since = Instant::now();
        Some(Lease {
            sessions: self.sessions.clone(),
            key,
            turn,
            timeout,
        })
    }
}
pub(super) struct Lease {
    sessions: Sessions,
    key: Key,
    turn: bool,
    timeout: Duration,
}
impl Lease {
    pub async fn close_when_idle(&self, socket: std::net::TcpStream) -> std::io::Result<()> {
        let mut delay = self.timeout;
        loop {
            tokio::time::sleep(delay).await;
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let entry = &sessions[&self.key];
            delay = if entry.turns > 0 {
                self.timeout
            } else {
                self.timeout.saturating_sub(entry.since.elapsed())
            };
            if delay.is_zero() {
                return socket.shutdown(std::net::Shutdown::Both);
            }
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let entry = sessions.get_mut(&self.key).expect("live idle lease");
        entry.users -= 1;
        if self.turn {
            entry.turns -= 1;
            entry.since = Instant::now();
        }
        if entry.users == 0 {
            sessions.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_by_default_and_zero() {
        for setting in [None, Some("0".into())] {
            assert!(
                Policy::parse(setting)
                    .unwrap()
                    .track("t", "s", false)
                    .is_none()
            );
        }
        assert!(Policy::parse(Some("-1".into())).is_err());
    }

    #[tokio::test]
    async fn active_turn_protects_socket_then_idle_peer_observes_eof() {
        let policy = Policy {
            timeout: Some(Duration::from_millis(30)),
            ..Default::default()
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        let worker = policy.track("one", "shared", false).unwrap();
        let turn = policy.track("one", "shared", true).unwrap();
        let other = policy.track("two", "shared", true).unwrap();
        let control = socket.into_std().unwrap();
        let retained = control.try_clone().unwrap();
        let expiry = tokio::spawn(async move {
            worker.close_when_idle(control).await.unwrap();
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(80), peer.read_u8())
                .await
                .is_err()
        );
        drop(turn);
        let mut byte = [0];
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), peer.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        expiry.await.unwrap();
        drop((other, retained));
        assert!(policy.sessions.lock().unwrap().is_empty());
    }
}
