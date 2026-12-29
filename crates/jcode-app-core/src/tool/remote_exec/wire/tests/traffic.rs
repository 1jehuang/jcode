//! Paired TCP measurement. Both ends use the real RPC pumps. Only execution
//! is a fixture: no shell, providers, external network or user workspace.
use super::*;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};
use std::time::Instant;
use tokio::net::{TcpListener, TcpStream, tcp::OwnedWriteHalf};

struct Meter(OwnedWriteHalf, Arc<AtomicU64>);

impl AsyncWrite for Meter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let sent = Pin::new(&mut self.0).poll_write(cx, data);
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

struct Link {
    client: Arc<Client>,
    bytes: Arc<AtomicU64>,
    worker: tokio::task::JoinHandle<Result<()>>,
    times: Vec<Duration>,
}

async fn link(wire: Wire, streams: &'static [&'static str]) -> Result<Link> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let runtime = TcpStream::connect(listener.local_addr()?).await?;
    let (device, _) = listener.accept().await?;
    runtime.set_nodelay(true)?;
    device.set_nodelay(true)?;
    let bytes = Arc::new(AtomicU64::new(0));
    let (r, w) = runtime.into_split();
    let (client, _) = spawn_client_io(
        BufReader::new(r),
        Meter(w, bytes.clone()),
        None,
        None,
        None,
        wire,
    );
    client.configure(WorkerCapabilities {
        bash_terminal: true,
        ..Default::default()
    });
    let (r, w) = device.into_split();
    let (tx, rx) = mpsc::unbounded_channel();
    let writer = transport::write_frames(Meter(w, bytes.clone()), rx, wire);
    let worker = tokio::spawn(async move {
        let receive = async move {
            let mut reader = BufReader::new(r);
            while let Some(frame) = wire.read(&mut reader).await? {
                let Frame::Call {
                    id,
                    bash_terminal_v1: Some(30_000),
                    ..
                } = frame
                else {
                    anyhow::bail!("wrong fixture request")
                };
                for &stream in streams {
                    tx.send(Frame::OutputChunk {
                        id,
                        stream: stream.into(),
                        data: "running tests\n".into(),
                    })
                    .unwrap();
                }
                tx.send(Frame::Result {
                    id,
                    title: Some("Check tests".into()),
                    output: "test fixture::example ... ok\n".repeat(16),
                    metadata: Some(json!({"exit_code":0})),
                    images: vec![],
                    error: None,
                })
                .unwrap();
            }
            Ok(())
        };
        tokio::try_join!(receive, writer)?;
        Ok(())
    });
    Ok(Link {
        client,
        bytes,
        worker,
        times: Vec::new(),
    })
}

#[tokio::test]
async fn paired_tcp_worker_rpc() -> Result<()> {
    measure("receipt", &[]).await?;
    measure("chunks+receipt", &["stdout", "stderr"]).await
}

async fn measure(profile: &str, streams: &'static [&'static str]) -> Result<()> {
    const WARMUP: u64 = 32;
    const SAMPLES: u64 = 256;
    let mut links = [
        link(Wire::Json, streams).await?,
        link(Wire::FormV1, streams).await?,
    ];
    for id in 1..=WARMUP + SAMPLES {
        // Alternate which codec goes first. Never assert timing on shared CI.
        for i in [0, 1] {
            let link = &mut links[(id as usize + i) % 2];
            let request = call(id);
            let start = Instant::now();
            let frame = link
                .client
                .submit(request)?
                .recv(Duration::from_secs(5))
                .await?;
            let elapsed = start.elapsed();
            assert!(
                matches!(frame, Frame::Result { id: reply, metadata: Some(ref m), .. } if reply == id && m["exit_code"] == 0)
            );
            if id == WARMUP {
                link.bytes.store(0, Ordering::Relaxed);
            } else if id > WARMUP {
                link.times.push(elapsed);
            }
        }
    }
    let bytes = links
        .each_ref()
        .map(|link| link.bytes.load(Ordering::Relaxed));
    assert!(bytes[1] < bytes[0]);
    for (mode, mut link) in ["json", "form.v1"].into_iter().zip(links) {
        drop(link.client);
        timeout(Duration::from_secs(5), link.worker).await???;
        link.times.sort_unstable();
        eprintln!(
            "worker-tcp {profile} {mode} n={SAMPLES} bytes={} p50={:?} p95={:?}",
            link.bytes.load(Ordering::Relaxed),
            link.times[link.times.len() / 2],
            link.times[link.times.len() * 95 / 100]
        );
    }
    Ok(())
}
