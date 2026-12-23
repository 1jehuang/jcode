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
            let field = |b: &[u8]| usize::try_from(u64::from_be_bytes(b.try_into().ok()?)).ok();
            let after = field(&metadata[..8])
                .zip(field(&metadata[8..16]))
                .filter(|pair| *pair != (0, 0));
            Request::Result {
                serving_model: kind[0] == b'M',
                after,
            }
        }
        b'W' => Request::Worker(metadata),
        _ => return Err(invalid()),
    };
    let socket = std::net::TcpStream::from(fd);
    socket.peer_addr()?;
    socket.set_nonblocking(true)?;
    Ok((TcpStream::from_std(socket)?, request))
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
            return rejected(stream).await;
        };
        match request {
            Request::Progress { probe } => {
                cancellation::handle_progress(
                    &mut stream,
                    ctx,
                    "GET",
                    session,
                    turn,
                    probe,
                    metrics,
                )
                .await
            }
            Request::Result {
                serving_model,
                after,
            } => {
                let receipts = response_usage::ReceiptHeaders::forwarded(serving_model, after);
                turns::handle_result(&mut stream, ctx, "GET", session, turn, receipts, metrics)
                    .await
            }
            Request::Worker(origin) => {
                reconnect(stream, turn, current, origin, metrics.clone()).await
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
            if let Ok(Ok((stream, op))) = tokio::time::timeout(LIMIT, receive(peer)).await {
                let _ = target.dispatch(stream, op).await;
            }
        });
    }
}
