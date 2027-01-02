//! Only a viewer re-exec can leave its inherited pin. Never ask the old
//! daemon to reload, release a session, or transfer a worker.
use super::*;
use crate::protocol::{Request, ServerEvent};
use crate::serverless_client::{
    UNVERIFIED, continuity::Recovery, credential_lifecycle, optional_serverless_env,
    pending_turn_id,
};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

// Do not generalize this compatibility exception to every build that
// happened to share one of these keys, including later in-place upgrades.
struct Predecessor {
    revision: &'static str,
    protocol: &'static str,
    sha256: &'static str,
}

const PREDECESSORS: [Predecessor; 2] = [
    Predecessor {
        revision: "03be30852",
        protocol: "desktop.reconcile-turn.v1",
        sha256: "a27dfccd489aeb139e6bebb941aa8056c45831572f9943fa02c6aaab77c2043c",
    },
    Predecessor {
        revision: "b873323f5",
        protocol: "desktop.stop-check.v2",
        sha256: "9ade9ec656de25ba4128a7801eafa1f0d874d80a5c3f217ad572c7b9bee9f761",
    },
];

fn inherited_reload(socket: &Path) -> bool {
    selected(socket)
        && crate::server::socket_path().as_os_str() == socket.as_os_str()
        && jcode_env::var("JCODE_RESUMING").as_deref() == Ok("1")
        && jcode_env::var("JCODE_RELOAD_FAST_START").as_deref() == Ok("1")
        && jcode_env::var_os("JCODE_SSH_REMOTE").is_none()
        && jcode_env::var_os("JCODE_PER_RUN_SERVER_OWNER_PID").is_none()
}

fn predecessor(socket: &Path) -> Option<(String, &'static Predecessor)> {
    if !inherited_reload(socket) {
        return None;
    }
    let provider = optional_serverless_env(PROVIDER_ENV).filter(|s| !s.is_empty())?;
    let native = optional_serverless_env(SERVERLESS_PROVIDER_ENV)?;
    let tenant = optional_serverless_env(SERVERLESS_TENANT_ENV)?;
    let grant = optional_serverless_env(SERVERLESS_GRANT_ENV)?;
    if !matches!(native.as_str(), "anthropic" | "openai")
        || !grant
            .rsplit_once('.')
            .is_some_and(|(_, signature)| !signature.is_empty())
        || credential_lifecycle::expiry(&grant, &tenant, &native).is_none()
    {
        return None;
    }
    for build in &PREDECESSORS {
        let Ok(key) = pool_path_for_relay(
            &provider,
            PREVIOUS,
            &[
                jcode_serverless::gateway::CAP_NATIVE_CONTINUITY_V1,
                build.protocol,
            ],
        ) else {
            // An incomplete launch context cannot establish a predecessor.
            return None;
        };
        if key.as_os_str() == socket.as_os_str() {
            return Some((provider, build));
        }
    }
    None
}

fn peer(stream: &UnixStream) -> Result<PathBuf> {
    let credentials = stream.peer_cred()?;
    ensure!(credentials.uid() == jcode_sys::geteuid(), UNVERIFIED);
    let pid = credentials
        .pid()
        .filter(|pid| *pid > 0)
        .context(UNVERIFIED)?;
    Ok(PathBuf::from(format!("/proc/{pid}/exe")))
}

/// An upgraded daemon can still be serving at a predecessor's socket. Verify
/// the peer, not a client version hint. Ping creates no placeholder session.
async fn detached(socket: &Path, build: &Predecessor, sid: &str) -> Result<(PathBuf, u64, u64)> {
    let meta = std::fs::symlink_metadata(socket)?;
    ensure!(
        meta.file_type().is_socket() && meta.uid() == jcode_sys::geteuid(),
        UNVERIFIED
    );
    let stream = UnixStream::connect(socket).await?;
    let exe = peer(&stream)?;
    let path = std::fs::read_link(&exe)?;
    let binary = std::fs::metadata(&exe)?;
    ensure!(
        path.ends_with(format!("builds/versions/{}/jcode", build.revision))
            && binary.uid() == jcode_sys::geteuid()
            && binary.mode() & 0o022 == 0,
        UNVERIFIED
    );
    confirm_departure(stream, sid).await?;
    Ok((exe, binary.dev(), binary.ino()))
}

async fn confirm_departure(stream: UnixStream, sid: &str) -> Result<()> {
    // Both predecessors remove the connection, then take the connections
    // write lock to clear the PID and append Closed. A first Pong can come
    // from the gap, with the marker gone by the time we read it. Order a
    // second Ping *after* observing absence: its read lock waits for that
    // save. Never retry a positive, ambiguous or failed ownership check.
    let mut stream = BufReader::new(stream);
    for id in [0, 1] {
        let mut ping = serde_json::to_vec(&Request::Ping { id })?;
        ping.push(b'\n');
        stream.get_mut().write_all(&ping).await?;
        let mut bytes = Vec::new();
        (&mut stream)
            .take(1024 * 1024)
            .read_until(b'\n', &mut bytes)
            .await?;
        ensure!(
            bytes.last() == Some(&b'\n')
                && stream.buffer().is_empty()
                && matches!(serde_json::from_slice::<ServerEvent>(&bytes)?,
                ServerEvent::Pong { id: response, user_connected_session_ids: Some(ids), .. }
                if response == id && !ids.iter().any(|s| s == sid)),
            UNVERIFIED
        );
        Recovery::require_unowned(sid)?;
    }
    Ok(())
}

fn matches_image(identity: &(PathBuf, u64, u64), build: &Predecessor) -> Result<bool> {
    let mut image = std::fs::File::open(&identity.0)?;
    let meta = image.metadata()?;
    ensure!(
        (meta.dev(), meta.ino()) == (identity.1, identity.2),
        UNVERIFIED
    );
    let mut hash = Sha256::new();
    std::io::copy(&mut image, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()) == build.sha256)
}

/// The ordinary pool can already belong to a different image. A handoff
/// requires exactly our image, so share one destination per image and scope
/// without probing, replacing or falling back to an existing ordinary pool.
pub(super) fn handoff_path(provider: &str) -> Result<PathBuf> {
    ensure!(
        matches!(
            jcode_env::var(SERVERLESS_PROVIDER_ENV).as_deref(),
            Ok("anthropic" | "openai")
        ),
        UNVERIFIED
    );
    let image = std::fs::metadata("/proc/self/exe")?;
    handoff_path_for_image(provider, image.dev(), image.ino())
}

fn handoff_path_for_image(provider: &str, dev: u64, ino: u64) -> Result<PathBuf> {
    let key = format!("jcode-interactive-handoff-v1:{dev}:{ino}");
    pool_path_for_relay(provider, key.as_bytes(), NATIVE_PROTOCOLS)
}

/// A socket name is not authentication. Verify the actual stream used
/// for Subscribe, not a previous readiness probe.
pub fn verify_reload_destination(stream: &UnixStream) -> Result<()> {
    let socket = crate::server::socket_path();
    let provider = launch_provider(&socket)?;
    ensure!(socket == handoff_path(&provider)?, UNVERIFIED);
    let actual = std::fs::metadata(peer(stream)?)?;
    let expected = std::fs::metadata("/proc/self/exe")?;
    ensure!(
        (actual.dev(), actual.ino()) == (expected.dev(), expected.ino()),
        UNVERIFIED
    );
    Ok(())
}

/// No pin changes on ordinary launches, unknown versions, ambiguous receipts
/// or live sessions. Once selected, startup errors are terminal, never a
/// reason to use the ordinary exchange/local fallback path.
pub async fn select_for_reload(
    socket: &Path,
    sid: &str,
    selfdev: bool,
) -> Result<Option<[u8; 32]>> {
    let prior = predecessor(socket);
    if prior.is_none() && (!inherited_reload(socket) || launch_provider(socket).is_err()) {
        return Ok(None);
    }
    if pending_turn_id(sid).is_none() || Recovery::waited_for_retiring_reader(sid).await {
        return Ok(None);
    }
    let Some((provider, build)) = prior else {
        return Ok(None);
    };
    let idle = || tokio::time::timeout(Duration::from_secs(2), detached(socket, build, sid));
    let Ok(Ok(identity)) = idle().await else {
        return Ok(None);
    };
    if !matches_image(&identity, build).unwrap_or(false) {
        return Ok(None);
    }
    let cwd = std::env::current_dir()?;
    let Ok((mut reader, session, digest)) = Recovery::for_relay_reload(sid, &cwd) else {
        return Ok(None);
    };
    if session.is_canary != selfdev {
        return Ok(None);
    }
    let Ok(Ok(grant)) = tokio::time::timeout(
        Duration::from_secs(12),
        reader.authenticate_reload(&session),
    )
    .await
    else {
        // Neither authentication errors nor timeouts authorize a fallback.
        // Do not expose the grant exchange or checkpoint in this error.
        anyhow::bail!(UNVERIFIED);
    };
    ensure!(
        matches!(idle().await, Ok(Ok(current)) if current == identity),
        UNVERIFIED
    );
    crate::soft_interrupt_store::passive_snapshot(sid)?;
    reader.recheck_relay(&session)?;
    crate::env::set_var(SERVERLESS_GRANT_ENV, grant);
    select_path(&provider, handoff_path(&provider)?)?;
    crate::logging::info("Selected a guarded serverless relay for a witnessed client reload");
    Ok(Some(digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_sandbox::AuthTestSandbox;
    use crate::serverless_client::continuity::tests::{Fixture, SID};
    use jcode_env::EnvVarGuard as Env;

    async fn next_ping(relay: &mut BufReader<UnixStream>, expected: u64) -> Result<()> {
        let mut line = String::new();
        ensure!(relay.read_line(&mut line).await? > 0);
        assert!(matches!(serde_json::from_str(&line)?, Request::Ping { id } if id == expected));
        Ok(())
    }

    const FIRST_PONG: &[u8] = b"{\"type\":\"pong\",\"id\":0,\"user_connected_session_ids\":[]}\n";
    const SECOND_PONG: &[u8] = b"{\"type\":\"pong\",\"id\":1,\"user_connected_session_ids\":[]}\n";

    #[tokio::test]
    async fn first_empty_pong_can_precede_the_final_closed_append() -> Result<()> {
        use crate::session::{Session, SessionStatus};
        let fixture = Fixture::new().await?;
        let mut saved = fixture.pending()?;
        saved.mark_active();
        saved.save()?;
        let (client, relay) = UnixStream::pair()?;
        let mut relay = BufReader::new(relay);
        let check = async {
            confirm_departure(client, SID).await?;
            Ok::<_, anyhow::Error>(Session::load_for_relay_handoff(SID)?.status)
        };
        let close = async {
            next_ping(&mut relay, 0).await?;
            // The first connection snapshot is already empty. Cleanup takes
            // the write lock and clears the marker before the write lands.
            saved.mark_closed();
            relay.get_mut().write_all(FIRST_PONG).await?;
            next_ping(&mut relay, 1).await?;
            saved.save()?;
            relay.get_mut().write_all(SECOND_PONG).await?;
            Ok::<_, anyhow::Error>(())
        };
        let (status, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::try_join!(check, close)
        })
        .await??;
        assert_eq!(status, SessionStatus::Closed);
        Ok(())
    }

    #[tokio::test]
    async fn departure_barrier_rejects_stale_pong_or_returning_owner() -> Result<()> {
        let _fixture = Fixture::new().await?;
        let dir = crate::storage::active_pids_dir().unwrap();
        std::fs::create_dir_all(&dir)?;
        let marker = dir.join(SID);
        let occupied =
            format!("{{\"type\":\"pong\",\"id\":1,\"user_connected_session_ids\":[\"{SID}\"]}}\n");
        for reply in [FIRST_PONG, occupied.as_bytes(), SECOND_PONG] {
            let (client, relay) = UnixStream::pair()?;
            let mut relay = BufReader::new(relay);
            let race = async {
                next_ping(&mut relay, 0).await?;
                relay.get_mut().write_all(FIRST_PONG).await?;
                next_ping(&mut relay, 1).await?;
                if reply == SECOND_PONG {
                    std::fs::write(&marker, "123")?;
                }
                relay.get_mut().write_all(reply).await?;
                Ok::<_, anyhow::Error>(())
            };
            let (result, peer) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(confirm_departure(client, SID), race)
            })
            .await?;
            peer?;
            assert!(result.is_err());
        }
        assert_eq!(std::fs::read_to_string(marker)?, "123");
        Ok(())
    }

    #[tokio::test]
    async fn handoff_pool_isolated_by_image_keeps_ordinary_and_scope_checks() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = super::super::tests::context(home.root());
        select("auto")?;
        let ordinary = crate::server::socket_path();
        let (client, _peer) = UnixStream::pair()?;
        assert!(verify_reload_destination(&client).is_err());
        let image = std::fs::metadata("/proc/self/exe")?;
        let handoff = handoff_path("auto")?;
        let other = handoff_path_for_image("auto", image.dev(), image.ino() ^ 1)?;
        assert_ne!(handoff, ordinary);
        assert_ne!(handoff, other);
        select_path("auto", other.clone())?;
        assert!(launch_provider(&other).is_err());
        select_path("auto", handoff.clone())?;
        assert_eq!(launch_provider(&handoff)?, "auto");
        assert_eq!(pool_path("auto")?, ordinary);
        let _renewed = Env::set(SERVERLESS_GRANT_ENV, "renewed");
        assert_eq!(handoff_path("auto")?, handoff);
        verify_reload_destination(&client)?;
        for (key, value) in [
            (SERVERLESS_TENANT_ENV, "other"),
            (SERVERLESS_PROVIDER_ENV, "worker"),
            ("JCODE_TOOL_PROFILE", "other"),
            ("GROK_HOME", "other-grok-home"),
        ] {
            let _changed = Env::set(key, value);
            assert!(launch_provider(&handoff).is_err());
            assert!(verify_reload_destination(&client).is_err());
        }
        Ok(())
    }

    #[test]
    fn only_the_exact_inherited_provider_protocol_and_reexec_qualify() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _context = super::super::tests::context(home.root());
        let _grant = Env::set(
            SERVERLESS_GRANT_ENV,
            "example-tenant:anthropic:4102444800.fixture",
        );
        let _provider = Env::set(PROVIDER_ENV, "auto");
        let _resume = Env::set("JCODE_RESUMING", "1");
        let _fast = Env::set("JCODE_RELOAD_FAST_START", "1");
        let _owner = Env::remove("JCODE_PER_RUN_SERVER_OWNER_PID");
        let _remote = Env::remove("JCODE_SSH_REMOTE");
        for prior in &PREDECESSORS {
            let socket = pool_path_for_relay(
                "auto",
                PREVIOUS,
                &[
                    jcode_serverless::gateway::CAP_NATIVE_CONTINUITY_V1,
                    prior.protocol,
                ],
            )?;
            let _pin = Env::set(SOCKET_ENV, &socket);
            let _sock = Env::set("JCODE_SOCKET", &socket);
            // Predecessors did not include local worker bindings in their keys.
            let _local = Env::set("OLLAMA_HOST", "http://localhost:23456");
            assert_eq!(predecessor(&socket).unwrap().1.revision, prior.revision);
            for (key, value) in [
                ("JCODE_RESUMING", "0"),
                ("JCODE_RELOAD_FAST_START", "0"),
                ("JCODE_SSH_REMOTE", "yes"),
                ("JCODE_PER_RUN_SERVER_OWNER_PID", "123"),
                ("JCODE_TOOL_PROFILE", "different"),
                (SOCKET_ENV, "/other"),
                (SERVERLESS_GRANT_ENV, "other:anthropic:4102444800.fixture"),
                (
                    SERVERLESS_GRANT_ENV,
                    "example-tenant:openai:4102444800.fixture",
                ),
                (SERVERLESS_GRANT_ENV, "example-tenant:anthropic:1234."),
                (SERVERLESS_RUNTIME_ENV, "local"),
                (PROVIDER_ENV, "other"),
            ] {
                let _changed = Env::set(key, value);
                assert!(predecessor(&socket).is_none(), "{key}");
            }
        }
        select("auto")?;
        assert!(predecessor(&crate::server::socket_path()).is_none());
        Ok(())
    }

    #[test]
    fn a_version_directory_name_does_not_establish_image_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        for build in &PREDECESSORS {
            let dir = root.path().join("builds/versions").join(build.revision);
            std::fs::create_dir_all(&dir)?;
            let file = dir.join("jcode");
            std::fs::write(&file, b"a different build")?;
            let m = file.metadata()?;
            assert!(!matches_image(&(file, m.dev(), m.ino()), build)?);
        }
        Ok(())
    }
}
