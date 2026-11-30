//! Purpose: Relay authenticated gateway traffic while observing token revocation.
//! Invariants: Revocation cancels both relay directions and one token cannot authorize another token's stream.
//! Outbound module/file tree:
//! crates/jcode-base/src/gateway/relay.rs
//! ├── crates/jcode-base/src/gateway/auth.rs
//! ├── crates/jcode-base/src/gateway/authority.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/transport/mod.rs
//! ├── external: futures_util [runtime]
//! ├── external: tokio [runtime]
//! └── external: tokio_tungstenite [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/gateway/relay.rs
//! └── crates/jcode-base/src/gateway.rs
use super::*;
use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_tungstenite::tungstenite::Message;

pub(super) async fn handle_ws_connection(
    tcp_stream: tokio::net::TcpStream,
    peer_addr: SocketAddr,
    authority: authority::Authority,
    client_tx: tokio::sync::mpsc::UnboundedSender<GatewayClient>,
) -> Result<()> {
    let mut revision = authority.subscribe()?;
    let auth = Arc::new(std::sync::Mutex::new(None::<(WsAuth, AuthorizedDevice)>));
    let auth_cb = Arc::clone(&auth);
    #[expect(
        clippy::result_large_err,
        reason = "Tungstenite callback requires ErrorResponse"
    )]
    let callback =
        |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
         response: tokio_tungstenite::tungstenite::handshake::server::Response| {
            if request.uri().path() != "/ws" {
                return Err(ws_error_response(
                    404,
                    "Not Found",
                    "WebSocket endpoint not found",
                ));
            }
            let ws_auth = extract_ws_auth(request)?;
            authority.refresh().map_err(|_| {
                ws_error_response(503, "Unavailable", "Device registry unavailable")
            })?;
            let device = authorize_ws_device(&revision.borrow(), &ws_auth.token)?;
            *auth_cb.lock().unwrap_or_else(|p| p.into_inner()) = Some((ws_auth, device));
            Ok(response)
        };
    let ws_stream = tokio_tungstenite::accept_hdr_async(tcp_stream, callback).await?;
    let (auth, device) = auth
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
        .ok_or_else(|| anyhow::anyhow!("Missing gateway identity"))?;
    if auth.source == WsAuthSource::Query {
        logging::info(&format!(
            "Gateway: {peer_addr} connected with deprecated query token auth"
        ));
    }
    // Refresh after upgrade too, covering a revoke between callback and admission.
    authority.refresh()?;
    anyhow::ensure!(
        revision.borrow().validate_token(&auth.token).is_some(),
        "Device revoked during upgrade"
    );
    authority.update(|registry| {
        anyhow::ensure!(
            registry.validate_token(&auth.token).is_some(),
            "Device revoked during upgrade"
        );
        registry.touch_device(&auth.token);
        Ok(())
    })?;
    let (server_stream, bridge_stream) = crate::transport::stream_pair()?;
    client_tx.send(GatewayClient {
        stream: server_stream,
        device_name: device.name,
        device_id: device.id,
    })?;
    let (mut sink, mut source) = ws_stream.split();
    let (reader, mut writer) = bridge_stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    let (pong_tx, mut pong_rx) = tokio::sync::mpsc::channel(8);
    let inbound = async {
        while let Some(message) = source.next().await {
            match message? {
                Message::Text(text) => {
                    writer.write_all(text.as_bytes()).await?;
                    if !text.ends_with('\n') {
                        writer.write_all(b"\n").await?;
                    }
                    writer.flush().await?;
                }
                Message::Close(_) => break,
                Message::Ping(data) => {
                    pong_tx.send(data).await?;
                }
                _ => {}
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    let outbound = async {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(20));
        loop {
            tokio::select! {
                result = lines.next_line() => {
                    let Some(line) = result? else { break; };
                    let text = line.trim_end();
                    if !text.is_empty() { sink.send(Message::Text(text.to_owned())).await?; }
                }
                Some(data) = pong_rx.recv() => { sink.send(Message::Pong(data)).await?; }
                _ = interval.tick() => { sink.send(Message::Ping(Vec::new())).await?; }
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    let revoked = async {
        loop {
            // Check before waiting, so a revision published before this future
            // was first polled cannot strand a revoked connection.
            if revision
                .borrow_and_update()
                .validate_token(&auth.token)
                .is_none()
            {
                break;
            }
            if revision.changed().await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        biased;
        _ = revoked => {}
        result = inbound => { result?; }
        result = outbound => { result?; }
    }
    // Dropping both futures and transport halves cancels blocked reads/writes
    // too. No detached relay tasks retain access after revocation.
    Ok(())
}
