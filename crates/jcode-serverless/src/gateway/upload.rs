//! Only authenticated session turn uploads can earn extra read time.

use super::{MAX_BODY_BYTES, REQUEST_READ_TIMEOUT, body_read_timeout};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::time::{Instant, timeout, timeout_at};

pub(super) const PROGRESS_BYTES: usize = 16 * 1024;
const TURN_BYTES_PER_SEC: u64 = 8 * 1024;

pub(super) async fn read_body(
    reader: &mut (impl AsyncRead + Unpin),
    body: &mut [u8],
    allow_grace: bool,
) -> bool {
    let baseline = body_read_timeout(body.len());
    if !allow_grace {
        return matches!(timeout(baseline, reader.read_exact(body)).await, Ok(Ok(_)));
    }

    // Keep the original deadline as a floor. Each complete block buys up to
    // 15 s for the next one, never a fresh budget for each byte. Even steady
    // progress cannot exceed the size-based limit or the old 32 MiB ceiling.
    let start = Instant::now();
    let mut deadline = start + baseline;
    let budget = REQUEST_READ_TIMEOUT + Duration::from_secs(body.len() as u64 / TURN_BYTES_PER_SEC);
    let limit = start + budget.min(body_read_timeout(MAX_BODY_BYTES));
    for block in body.chunks_mut(PROGRESS_BYTES) {
        if !matches!(
            timeout_at(deadline, reader.read_exact(block)).await,
            Ok(Ok(_))
        ) || Instant::now() > deadline
        {
            return false;
        }
        deadline = deadline.max((Instant::now() + REQUEST_READ_TIMEOUT).min(limit));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::{
        GRANT_HEADER, GatewayHandlers, GatewayMetrics, SecretString, TenantGrantSigner, TenantId,
        handle_request,
    };
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncWriteExt, duplex};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::sleep;

    const CHAT: usize = 500 * 1024;

    #[tokio::test(start_paused = true)]
    async fn slow_chat_can_finish_past_its_original_deadline() {
        let (mut tx, mut rx) = duplex(4096);
        let mut body = vec![0; CHAT];
        let payload: Vec<u8> = (0..CHAT).map(|n| (n % 251) as u8).collect();
        let start = Instant::now();
        let feed = async {
            // Initial silence longer than the progress window must not cut
            // short the original 22 s. Then send about 16 KiB/s.
            sleep(Duration::from_secs(17)).await;
            for part in payload.chunks(PROGRESS_BYTES) {
                tx.write_all(part).await.unwrap();
                sleep(Duration::from_secs(1)).await;
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            _ = feed => unreachable!(),
            complete = read_body(&mut rx, &mut body, true) => assert!(complete),
        }
        assert!(start.elapsed() > body_read_timeout(CHAT));
        assert!(body == payload);
    }

    // Hold the write half open even after the last scheduled write. Tokio
    // advances the clock only when the bounded pipe has been drained.
    async fn expect_timeout(len: usize, writes: &[usize], interval: u64, expected: u64) {
        let (mut tx, mut rx) = duplex(4096);
        let mut body = vec![0; len];
        let start = Instant::now();
        let feed = async {
            for &n in writes {
                sleep(Duration::from_secs(interval)).await;
                tx.write_all(&vec![1; n]).await.unwrap();
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            _ = feed => unreachable!(),
            complete = read_body(&mut rx, &mut body, true) => assert!(!complete),
        }
        assert_eq!(start.elapsed().as_secs(), expected);
    }

    #[tokio::test(start_paused = true)]
    async fn stalls_and_trickles_do_not_renew_grace() {
        expect_timeout(CHAT, &[], 0, 22).await;
        expect_timeout(CHAT, &[1; 8], 4, 22).await;
        expect_timeout(CHAT, &[PROGRESS_BYTES], 10, 25).await;
        expect_timeout(CHAT, &[PROGRESS_BYTES, 1, 1], 10, 25).await;
    }

    #[tokio::test(start_paused = true)]
    async fn even_regular_progress_cannot_exceed_either_cap() {
        // 500 KiB at 8 KiB/s plus 15 s, then a larger body for which
        // that budget would exceed the original 32 MiB deadline.
        expect_timeout(CHAT, &[PROGRESS_BYTES; 10], 10, 77).await;
        expect_timeout(5 * 1024 * 1024, &[PROGRESS_BYTES; 60], 10, 527).await;
    }

    #[tokio::test(start_paused = true)]
    async fn only_signed_turn_posts_get_grace_and_all_incomplete_reads_refuse_before_dispatch()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let signer = TenantGrantSigner::new(SecretString::new("upload-test"));
        let grant = signer.issue(&TenantId::remote("fixture")?, "anthropic", 3600);
        let valid = Some(grant.expose());
        let turn = "POST /v1/sessions/room/turn";
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        for (route, token, truncate, expected) in [
            (turn, None, false, 22),
            (turn, Some("bad.signature"), false, 22),
            ("POST /v1/auth/exchange", valid, false, 22),
            ("GET /v1/sessions/room/turn", valid, false, 22),
            (
                "POST /v1/sessions/room/turns/id/interleave",
                valid,
                false,
                22,
            ),
            (turn, valid, false, 25),
            ("POST /v1/sessions/room/scoped-turn", valid, false, 25),
            (turn, valid, true, 10),
        ] {
            let mut client = TcpStream::connect(listener.local_addr()?).await?;
            client.set_nodelay(true)?;
            let (server, _) = listener.accept().await?;
            let header = token
                .map(|t| format!("{GRANT_HEADER}: {t}\r\n"))
                .unwrap_or_default();
            client
                .write_all(
                    format!("{route} HTTP/1.1\r\n{header}Content-Length: {CHAT}\r\n\r\n")
                        .as_bytes(),
                )
                .await?;
            server.readable().await?;
            let mut prefix = br#"{"prompt":"not sent","provider":"anthropic"}"#.to_vec();
            prefix.resize(PROGRESS_BYTES, b' ');
            let metrics = Arc::new(Mutex::new(GatewayMetrics::new(
                String::new(),
                root.path().into(),
            )));
            let request = handle_request(
                server,
                root.path().into(),
                String::new(),
                signer.clone(),
                GatewayHandlers::default(),
                metrics.clone(),
            );
            let start = Instant::now();
            let (outcome, ()) = tokio::join!(biased; request, async {
                sleep(Duration::from_secs(10)).await;
                client.write_all(&prefix).await.unwrap();
                if truncate {
                    client.shutdown().await.unwrap();
                }
                tokio::task::yield_now().await;
            });
            outcome?;
            assert_eq!(start.elapsed().as_secs(), expected, "{route}");
            let mut wire = String::new();
            client.read_to_string(&mut wire).await?;
            assert_eq!(
                wire,
                "HTTP/1.1 408 Request Timeout\r\nContent-Type: text/plain\r\nContent-Length: 17\r\nConnection: close\r\n\r\nbody read timeout"
            );
            assert!(metrics.lock().unwrap().tenants_seen.is_empty());
        }
        Ok(())
    }
}
