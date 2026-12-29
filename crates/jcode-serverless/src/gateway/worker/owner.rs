//! A rolling cutover redirects new TCP connections, not the running executor.
//! Pass an authenticated connection directly to the live lease holder. There is
//! no general HTTP proxy, address from a header, forwarded grant or turn body.
//! An abstract socket vanishes with its owner even on an unclean process exit.
use super::*;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::{fd::AsFd, unix::fs::MetadataExt};
use std::sync::Weak;
use tokio::io::Interest;
use tokio::net::{UnixListener, UnixStream};

const LIMIT: Duration = Duration::from_secs(1);

pub(super) enum Request {
    Progress {
        probe: bool,
    },
    Result {
        serving_model: bool,
        after: Option<(usize, usize)>,
    },
    Cancel,
    Worker([u8; 32]),
}

fn address(ctx: &TenantContext, session: &str, turn: &str) -> Result<String> {
    // Pin the existing private lock without creating it, following symlinks or
    // ever taking the turn lease. Distinct volumes cannot route into each other.
    let file = ctx
        .store()
        .scoped_reader(format!("handoffs/{session}.lock"))?;
    let stat = file.metadata()?;
    let scope = (
        stat.dev(),
        stat.ino(),
        ctx.tenant_id().as_key(),
        session,
        turn,
    );
    let key = Sha256::digest(serde_json::to_vec(&scope)?);
    Ok(format!("\0jcode-owner-v1-{key:x}"))
}

fn same_service(socket: &UnixStream) -> bool {
    socket
        .peer_cred()
        .is_ok_and(|p| p.uid() == rustix::process::geteuid().as_raw())
}

pub(in crate::gateway) async fn route_read(
    stream: &TcpStream,
    ctx: &TenantContext,
    session: &str,
    turn: &str,
    endpoint: &str,
    receipts: &response_usage::ReceiptHeaders,
    metrics: &Metrics,
) -> bool {
    let request = match endpoint {
        "progress" => Request::Progress {
            probe: receipts.probe(),
        },
        "result" => Request::Result {
            serving_model: receipts.serving_model,
            after: receipts.after(),
        },
        _ => return false,
    };
    valid_session_id(session)
        && continuity::uuid(turn)
        && live(metrics, ctx, session, turn).is_none()
        && transfer(stream, ctx, session, turn, request).await
}

pub(in crate::gateway) async fn route_cancel(
    stream: &TcpStream,
    ctx: &TenantContext,
    session: &str,
    turn: &str,
) -> bool {
    transfer(stream, ctx, session, turn, Request::Cancel).await
}

pub(super) async fn transfer(
    stream: &TcpStream,
    ctx: &TenantContext,
    session: &str,
    turn: &str,
    request: Request,
) -> bool {
    let Ok(addr) = address(ctx, session, turn) else {
        return false;
    };
    let send = async {
        let mut peer = UnixStream::connect(addr).await?;
        if !same_service(&peer) {
            return Ok(false);
        }
        // Old owners ignore the 32 bytes on reads and return full snapshots.
        // Old senders zero them. Never reinterpret a worker fingerprint.
        let mut metadata = [0u8; 32];
        let kind = match request {
            Request::Progress { probe } => {
                metadata[0] = u8::from(probe);
                b'P'
            }
            Request::Result {
                serving_model,
                after,
            } => {
                if let Some((events, text)) = after {
                    metadata[..8].copy_from_slice(&(events as u64).to_be_bytes());
                    metadata[8..16].copy_from_slice(&(text as u64).to_be_bytes());
                }
                if serving_model { b'M' } else { b'R' }
            }
            Request::Cancel => b'C',
            Request::Worker(origin) => {
                metadata = origin;
                b'W'
            }
        };
        peer.write_all(&metadata).await?;
        // The single final byte and the socket are transferred atomically.
        // After success the accepting generation never reads or writes again.
        peer.async_io(Interest::WRITABLE, || {
            let fds = [stream.as_fd()];
            let mut buf = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut control = SendAncillaryBuffer::new(&mut buf);
            if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
                return Ok(false);
            }
            Ok(sendmsg(
                &peer,
                &[IoSlice::new(&[kind])],
                &mut control,
                SendFlags::NOSIGNAL,
            )? == 1)
        })
        .await
    };
    matches!(tokio::time::timeout(LIMIT, send).await, Ok(Ok(true)))
}

async fn receive(mut peer: UnixStream) -> io::Result<(TcpStream, Request)> {
    let mut metadata = [0; 32];
    peer.read_exact(&mut metadata).await?;
    let invalid = || io::Error::other("invalid owner request");
    let mut kind = [0];
    let fd = peer
        .async_io(Interest::READABLE, || {
            let mut buf = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut control = RecvAncillaryBuffer::new(&mut buf);
            let msg = recvmsg(
                &peer,
                &mut [IoSliceMut::new(&mut kind)],
                &mut control,
                RecvFlags::CMSG_CLOEXEC,
            )?;
            if msg.bytes != 1 || !(msg.flags - rustix::net::ReturnFlags::CMSG_CLOEXEC).is_empty() {
                return Err(invalid());
            }
            let mut cmsgs = control.drain();
            let Some(RecvAncillaryMessage::ScmRights(mut fds)) = cmsgs.next() else {
                return Err(invalid());
            };
            let fd = fds.next().ok_or_else(invalid)?;
            if fds.next().is_some() || cmsgs.next().is_some() {
                return Err(invalid());
            }
            Ok(fd)
        })
        .await?;
    let request = match kind[0] {
        b'P' => Request::Progress {
            probe: metadata[0] == 1,
        },
        b'R' | b'M' => {
            // An offset that cannot fit on this host requests a full snapshot,
            // just like the zeroed metadata from an older sender.
            let field = |b: &[u8]| {
                let value = u64::from_be_bytes(*b.first_chunk()?);
                let Ok(offset) = usize::try_from(value) else {
                    return None;
                };
                Some(offset)
            };
            let after = field(&metadata[..8])
                .zip(field(&metadata[8..16]))
                .filter(|pair| *pair != (0, 0));
            Request::Result {
                serving_model: kind[0] == b'M',
                after,
            }
        }
        b'C' if metadata == [0; 32] => Request::Cancel,
        b'W' => Request::Worker(metadata),
        _ => return Err(invalid()),
    };
    let socket = std::net::TcpStream::from(fd);
    socket.peer_addr()?;
    socket.set_nonblocking(true)?;
    Ok((TcpStream::from_std(socket)?, request))
}

#[cfg(test)]
#[tokio::test]
async fn queued_read_cannot_claim_or_reject_the_next_leg() -> Result<()> {
    use tokio::io::AsyncReadExt;
    let root = tempfile::tempdir()?;
    let ctx = TenantContext::remote(
        crate::TenantId::remote("tenant")?,
        root.path(),
        "unused",
        crate::SecretString::new("test"),
    )?;
    let metrics = Arc::new(StdMutex::new(GatewayMetrics::new(
        "unused".into(),
        root.path().to_owned(),
    )));
    let registry = metrics.lock().unwrap().cancellations.clone();
    let turn = uuid::Uuid::new_v4().to_string();
    let prior = registry.register("tenant", "session", &turn)?;
    let target = Target {
        ctx,
        session: "session".into(),
        turn: turn.clone(),
        active: Arc::downgrade(&prior.progress),
        metrics,
    };
    // Dispatch can be scheduled after the lease has already moved on.
    drop(prior);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    for replacement in [false, true] {
        let next = replacement.then(|| registry.register("tenant", "session", &turn).unwrap());
        for request in [
            Request::Result {
                serving_model: true,
                after: Some((0, 3)),
            },
            Request::Progress { probe: true },
            Request::Cancel,
        ] {
            let mut client = TcpStream::connect(listener.local_addr()?).await?;
            let (stream, _) = listener.accept().await?;
            target.dispatch(stream, request).await?;
            let mut response = String::new();
            client.read_to_string(&mut response).await?;
            assert!(response.starts_with("HTTP/1.1 503 "), "{response}");
        }
        if let Some(next) = next {
            assert!(!next.progress.snapshot().delivery_lost);
            assert!(!*next.signal.borrow());
        }
    }
    Ok(())
}

struct Target {
    ctx: TenantContext,
    session: String,
    turn: String,
    active: Weak<LiveProgress>,
    metrics: Metrics,
}

impl Target {
    async fn dispatch(&self, mut stream: TcpStream, request: Request) -> Result<()> {
        let Self {
            ctx,
            session,
            turn,
            active,
            metrics,
        } = self;
        let Some(current) =
            live(metrics, ctx, session, turn).filter(|p| Weak::ptr_eq(&Arc::downgrade(p), active))
        else {
            // A read may have queued just as the owner committed. Only the
            // front has the full terminal opt-ins. Let it retry the GET, not
            // the turn, rather than returning a permanent worker rejection.
            return match request {
                Request::Progress { .. } | Request::Result { .. } => {
                    respond(
                        &mut stream,
                        "503 Service Unavailable",
                        "text/plain",
                        b"turn owner changed",
                    )
                    .await
                }
                Request::Cancel => cancellation::unconfirmed(&mut stream).await,
                Request::Worker(_) => rejected(stream).await,
            };
        };
        match request {
            Request::Progress { probe } => current.respond_progress(&mut stream, probe).await,
            Request::Result {
                serving_model,
                after,
            } => {
                let receipts = response_usage::ReceiptHeaders::forwarded(serving_model, after);
                turns::respond_pending(&mut stream, &current, &receipts).await
            }
            Request::Cancel => {
                let registry = metrics
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .cancellations
                    .clone();
                cancellation::cancel_live(&mut stream, ctx, session, turn, &registry, &current)
                    .await
            }
            Request::Worker(origin) => {
                // A forwarded socket carries only the affinity fingerprint.
                // Never infer a framing offer from the previous connection.
                reconnect(stream, turn, current, origin, false, metrics.clone()).await
            }
        }
    }
}

/// The listener, unlike individual accepted sockets, must drop synchronously
/// before the turn lease is released. A fast handoff can reuse this exact ID.
pub(in crate::gateway) async fn drive<F: Future>(
    ctx: &TenantContext,
    session: &str,
    turn: &str,
    active: &Arc<LiveProgress>,
    metrics: &Metrics,
    execute: F,
) -> F::Output {
    if !routable(ctx, session, turn) {
        return execute.await;
    }
    let binding = address(ctx, session, turn).and_then(|addr| Ok(UnixListener::bind(addr)?));
    let Ok(listener) = binding else {
        // A missing route is not permission to restart a turn or switch hosts.
        oplog::log("gateway live owner route unavailable");
        return execute.await;
    };
    let target = Arc::new(Target {
        ctx: ctx.clone(),
        session: session.to_owned(),
        turn: turn.to_owned(),
        active: Arc::downgrade(active),
        metrics: metrics.clone(),
    });
    tokio::pin!(execute);
    loop {
        let accepted = tokio::select! {
            biased;
            output = &mut execute => return output,
            accepted = listener.accept() => accepted,
        };
        let Ok((peer, _)) = accepted else {
            return execute.await;
        };
        if !same_service(&peer) {
            continue;
        }
        let target = target.clone();
        tokio::spawn(async move {
            if let Ok(Ok((stream, op))) = tokio::time::timeout(LIMIT, receive(peer)).await
                && target.dispatch(stream, op).await.is_err()
            {
                // The socket was transferred. Retrying could duplicate an operation.
                oplog::log("gateway live owner dispatch failed");
            }
        });
    }
}
