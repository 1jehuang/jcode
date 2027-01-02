//! Lose a real worker frame after the write has executed. The other HTTP
//! connections, including progress probes and the original turn, stay live.
use super::*;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::task::AbortOnDropHandle;

pub(super) struct Cut {
    pub url: String,
    pub answers: Arc<AtomicUsize>,
    _accept: AbortOnDropHandle<()>,
}

impl Cut {
    pub async fn start(target: SocketAddr) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let answers = Arc::new(AtomicUsize::new(0));
        let count = answers.clone();
        let accept = tokio::spawn(async move {
            let mut peers = tokio::task::JoinSet::new();
            while let Ok((client, _)) = listener.accept().await {
                let count = count.clone();
                peers.spawn(async move {
                    let (mut input, mut output) = client.into_split();
                    let (mut reader, mut writer) = TcpStream::connect(target).await?.into_split();
                    tokio::select! {
                        _ = tokio::io::copy(&mut input, &mut writer) => (),
                        result = async {
                            // Both lines carry control frames as JSON, inside
                            // the size-delimited envelope for a Form socket.
                            let needle = br#""answer":{"request_id":"one""#;
                            let mut tail = Vec::new();
                            let mut data = [0u8;8192];
                            loop {
                                let n = reader.read(&mut data).await?;
                                if n == 0 { break; }
                                tail.extend_from_slice(&data[..n]);
                                if tail.windows(needle.len()).any(|w| w == needle)
                                    && count.fetch_add(1, Ordering::SeqCst) == 0 {
                                    // A split frame must also count as EOF,
                                    // never as a partially valid receipt.
                                    break;
                                }
                                tail.drain(..tail.len().saturating_sub(needle.len()-1));
                                output.write_all(&data[..n]).await?;
                            }
                            Ok::<_,std::io::Error>(())
                        } => result?,
                    }
                    Ok::<_, std::io::Error>(())
                });
            }
        });
        Ok(Self {
            url,
            answers,
            _accept: AbortOnDropHandle::new(accept),
        })
    }
}
