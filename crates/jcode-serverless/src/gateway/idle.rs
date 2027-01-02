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
            let entry = sessions
                .get(&self.key)
                .ok_or_else(|| std::io::Error::other("idle lease no longer tracked"))?;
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
        let Some(entry) = sessions.get_mut(&self.key) else {
            return;
        };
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

#[cfg(test)]
#[tokio::test]
async fn upgraded_idle_connection_closes_and_leaves_transcript_untouched() {
    const ID: &str = "1cc910bd-8ffe-4a6b-994d-d7a13ab1552f";
    for (headers, expected) in [
        (String::new(), None),
        (
            format!("{CLIENT_ENV_HEADER}: {}\r\n", ID.to_uppercase()),
            Some(ID),
        ),
        (format!("{CLIENT_ENV_HEADER}: malformed\r\n"), None),
        (
            format!("{CLIENT_ENV_HEADER}: {ID}\r\n{CLIENT_ENV_HEADER}: {ID}\r\n"),
            None,
        ),
    ] {
        check_idle_handshake(headers, expected, "", false, false).await;
    }
    check_idle_handshake(
        String::new(),
        None,
        ", probe_env.v1 , env.status.v1 ",
        true,
        false,
    )
    .await;
    check_idle_handshake(
        String::new(),
        None,
        ",probe_env.v10,bash.terminal.v10,env.status.v10",
        false,
        false,
    )
    .await;
    check_idle_handshake(String::new(), None, ", bash.terminal.v1 ", false, true).await;
}

#[cfg(test)]
async fn check_idle_handshake(
    headers: String,
    expected: Option<&'static str>,
    extra_caps: &str,
    expect_probe: bool,
    expect_terminal: bool,
) {
    let root = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("idle-test"));
    let tenant = TenantId::remote("tenant").unwrap();
    let grant = signer.issue(&tenant, "gateway", 60);
    let endpoint = "http://127.0.0.1:1";
    let ctx = TenantContext::remote(tenant, root.path(), endpoint, grant.clone()).unwrap();
    let path = "sessions/test.json";
    let history = br#"{"turns":[{"prompt":"already saved"}]}"#;
    ctx.store().write_scoped(path, history).unwrap();
    let mut metrics = GatewayMetrics::new(endpoint.into(), root.path().into());
    metrics.idle.timeout = Some(Duration::from_millis(30));
    let metrics = Arc::new(StdMutex::new(metrics));
    let server_metrics = metrics.clone();
    let storage = root.path().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let handlers = GatewayHandlers {
            worker_attach: Some(Arc::new(move |_, _, mut stream, _, _, client_env, caps| {
                assert_eq!(client_env.as_deref(), expected);
                assert_eq!(caps.probe, expect_probe);
                assert_eq!(caps.status, expect_probe);
                assert_eq!(caps.bash_terminal, expect_terminal);
                Box::pin(async move {
                    assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
                })
            })),
            ..Default::default()
        };
        handle_request(
            stream,
            storage,
            endpoint.into(),
            signer,
            handlers,
            server_metrics,
        )
        .await
        .unwrap();
    });
    let mut peer = TcpStream::connect(addr).await.unwrap();
    peer.write_all(format!("POST /v1/sessions/test/worker HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\nUpgrade: {WORKER_UPGRADE_PROTOCOL}\r\nConnection: Upgrade\r\n{headers}{CAPABILITIES_HEADER}: {CAP_EXEC_WORKER_V1},{CAP_IDLE_CLOSE_V1}{extra_caps}\r\n\r\n", grant.expose()).as_bytes()).await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(2), peer.read_to_string(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert!(reply.starts_with("HTTP/1.1 101"), "{reply}");
    server.await.unwrap();
    assert_eq!(ctx.store().read_scoped(path).unwrap(), history);
    let closed: Vec<ClosedSessionSnapshot> =
        serde_json::from_slice(&std::fs::read(root.path().join("closed_sessions.json")).unwrap())
            .unwrap();
    assert_eq!(closed[0].session_id, "test");
}
