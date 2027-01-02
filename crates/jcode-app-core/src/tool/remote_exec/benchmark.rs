//! Optional isolated guest test. Count worker bytes before SSH framing, and
//! time the whole RPC through the guest's Form monitor and real tool registry.
use super::*;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};
use tokio::io::ReadBuf;
use tokio::time::timeout;

pub(super) struct Meter<S>(pub(super) S, pub(super) Arc<AtomicU64>);

impl<S: AsyncRead + Unpin> AsyncRead for Meter<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.0).poll_read(cx, buf);
        self.1
            .fetch_add((buf.filled().len() - before) as u64, Ordering::Relaxed);
        read
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Meter<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let sent = Pin::new(&mut self.0).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = sent {
            self.1.fetch_add(n as u64, Ordering::Relaxed);
        }
        sent
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

struct Peer {
    client: Arc<Client>,
    bytes: Arc<AtomicU64>,
    times: Vec<Duration>,
}

async fn open<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    stream: S,
    offer: bool,
) -> Result<Peer> {
    let bytes = Arc::new(AtomicU64::new(0));
    let (reader, mut writer) = tokio::io::split(Meter(stream, bytes.clone()));
    let mut reader = BufReader::new(reader);
    let probe = Frame::ProbeEnv {
        id: 1,
        working_dir: Some("/home/jcode".into()),
        health_only: false,
        wire_form_v1: offer,
    };
    let mut data = Vec::new();
    Wire::Json.encode(&probe, &mut data)?;
    writer.write_all(&data).await?;
    writer.flush().await?;
    let Some(Frame::EnvInfo {
        id: 1,
        wire_form_v1_ack,
        status_v1: true,
        info,
    }) = timeout(Duration::from_secs(10), Wire::Json.read(&mut reader)).await??
    else {
        anyhow::bail!("expected worker probe reply");
    };
    anyhow::ensure!(
        wire_form_v1_ack == offer,
        "guest did not select the offered wire"
    );
    assert_eq!(info.os, "linux");
    assert_eq!(info.working_dir, Some("/home/jcode".into()));
    let (client, _) = spawn_client_io(
        reader,
        writer,
        None,
        None,
        None,
        Wire::negotiated(wire_form_v1_ack),
    );
    client.enable_status();
    Ok(Peer {
        client,
        bytes,
        times: Vec::new(),
    })
}

pub(crate) async fn measure_guest<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    control: S,
    offered: S,
) -> Result<()> {
    let mut peers = [open(control, false).await?, open(offered, true).await?];
    const WARM: usize = 16;
    const N: usize = 128;
    for (profile, name) in ["ping", "read"].into_iter().enumerate() {
        let mut reference = None;
        for round in 0..WARM + N {
            let id = (2 + profile * (WARM + N) + round) as u64;
            for i in [round % 2, 1 - round % 2] {
                let peer = &mut peers[i];
                // Immutable fixture source, outside the guest's per-test scratch volume.
                let request = if profile == 0 {
                    Frame::EnvPing { id }
                } else {
                    Frame::Call {
                        id,
                        name: "read".into(),
                        input: serde_json::json!({"file_path":"/opt/execution/guest.py","intent":"Read the offline fixture"}),
                        session_id: "guest-test".into(),
                        message_id: "m".into(),
                        tool_call_id: format!("t{id}"),
                        working_dir: Some("/home/jcode".into()),
                        outer_handoff: false,
                        bash_terminal_v1: None,
                    }
                };
                let start = Instant::now();
                let reply = peer
                    .client
                    .submit(request)?
                    .recv(Duration::from_secs(5))
                    .await?;
                let elapsed = start.elapsed();
                match reply {
                    Frame::EnvPong { id: n } if profile == 0 && n == id => {}
                    Frame::Result {
                        id: n,
                        output,
                        error: None,
                        ..
                    } if profile == 1 && n == id => {
                        assert!(output.len() > 4096);
                        if let Some(prior) = &reference {
                            assert!(prior == &output, "guest read output changed");
                        } else {
                            reference = Some(output);
                        }
                    }
                    _ => anyhow::bail!("unexpected {name} response"),
                }
                if round + 1 == WARM {
                    peer.bytes.store(0, Ordering::Relaxed);
                } else if round >= WARM {
                    peer.times.push(elapsed);
                }
            }
        }
        for (label, peer) in ["json", "form.v1"].into_iter().zip(&mut peers) {
            peer.times.sort_unstable();
            println!(
                "worker-ssh {name} {label} n={N} bytes={} p50={:?} p95={:?}",
                peer.bytes.load(Ordering::Relaxed),
                (peer.times[N / 2 - 1] + peer.times[N / 2]) / 2,
                peer.times[(N * 95).div_ceil(100) - 1]
            );
            peer.times.clear();
        }
        assert!(peers[1].bytes.load(Ordering::Relaxed) < peers[0].bytes.load(Ordering::Relaxed));
    }
    Ok(())
}
