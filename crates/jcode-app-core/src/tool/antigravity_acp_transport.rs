//! Minimal ACP v1 client for the official Antigravity CLI.
//!
//! Deliberately advertises no client-side tools, filesystem or terminal access.
//! Permission requests are always cancelled. Authentication remains owned by agy.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_MESSAGES: usize = 100_000;

pub(super) async fn run_task(prompt: &str, cwd: &Path) -> Result<String> {
    ensure!(
        prompt.len() <= MAX_MESSAGE_BYTES / 2,
        "ACP prompt is too large"
    );
    let cwd = tokio::fs::canonicalize(cwd)
        .await
        .context("Resolve ACP working directory")?;
    ensure!(cwd.is_dir(), "ACP working directory is not a directory");
    let cwd_text = cwd
        .to_str()
        .context("ACP working directory must be UTF-8")?;
    let mut child = tokio::process::Command::new("agy")
        .arg("acp")
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Start Antigravity ACP (install and authenticate the official agy CLI)")?;
    let stdin = child.stdin.take().context("Missing ACP stdin")?;
    let stdout = child.stdout.take().context("Missing ACP stdout")?;
    // The tool owns the configurable timeout and cancellation deadline.
    let result = exchange(stdout, stdin, prompt, cwd_text).await;
    // A completed prompt does not terminate an ACP server. Close pipes (exchange
    // owns them), kill and reap on both success and failure. Drop also kills on
    // cancellation of this future, including while waiting for protocol traffic.
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    result
}

struct Client<R, W> {
    reader: BufReader<R>,
    writer: W,
    messages: usize,
    text: String,
    tools: String,
    session: Option<String>,
}

async fn exchange<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: R,
    writer: W,
    prompt: &str,
    cwd: &str,
) -> Result<String> {
    let mut client = Client {
        reader: BufReader::new(reader),
        writer,
        messages: 0,
        text: String::new(),
        tools: String::new(),
        session: None,
    };
    let initialized = client
        .request(
            1,
            "initialize",
            json!({
                "protocolVersion": 1, "clientCapabilities": {},
                "clientInfo": {"name": "jcode", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
    ensure!(
        initialized.get("protocolVersion").and_then(Value::as_u64) == Some(1),
        "Antigravity ACP did not negotiate protocol version 1"
    );
    let session = client
        .request(2, "session/new", json!({"cwd": cwd, "mcpServers": []}))
        .await?;
    let session = session
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .context("ACP session/new omitted sessionId")?
        .to_owned();
    client.session = Some(session.clone());
    let result = client
        .request(
            3,
            "session/prompt",
            json!({
                "sessionId": session, "prompt": [{"type": "text", "text": prompt}]
            }),
        )
        .await?;
    let reason = result
        .get("stopReason")
        .and_then(Value::as_str)
        .context("ACP session/prompt omitted stopReason")?;
    if !client.tools.is_empty() {
        append_bounded(&mut client.text, "\n\nTool activity:\n", client.tools.len())?;
        client.text.push_str(&client.tools);
    }
    if reason != "end_turn" {
        let note = format!("\n[ACP stopped: {reason}]\n");
        append_bounded(&mut client.text, &note, 0)?;
    }
    Ok(client.text)
}

fn append_bounded(output: &mut String, text: &str, other_bytes: usize) -> Result<()> {
    ensure!(
        output
            .len()
            .saturating_add(text.len())
            .saturating_add(other_bytes)
            <= MAX_OUTPUT_BYTES,
        "ACP output exceeded size limit"
    );
    output.push_str(text);
    Ok(())
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Client<R, W> {
    async fn send(&mut self, value: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&value)?;
        ensure!(
            bytes.len() <= MAX_MESSAGE_BYTES,
            "ACP outgoing message exceeded size limit"
        );
        bytes.push(b'\n');
        self.writer
            .write_all(&bytes)
            .await
            .context("Write ACP message")?;
        self.writer.flush().await.context("Flush ACP message")
    }

    async fn read(&mut self) -> Result<Value> {
        ensure!(
            self.messages < MAX_MESSAGES,
            "ACP message count exceeded limit"
        );
        self.messages += 1;
        let mut line = Vec::new();
        loop {
            let available = self.reader.fill_buf().await.context("Read ACP message")?;
            ensure!(
                !available.is_empty(),
                "ACP subprocess closed stdout before replying"
            );
            let count = available
                .iter()
                .position(|b| *b == b'\n')
                .map(|n| n + 1)
                .unwrap_or(available.len());
            ensure!(
                line.len().saturating_add(count) <= MAX_MESSAGE_BYTES,
                "ACP incoming message exceeded size limit"
            );
            let done = available[count - 1] == b'\n';
            line.extend_from_slice(&available[..count]);
            self.reader.consume(count);
            if done {
                break;
            }
        }
        let value: Value = serde_json::from_slice(&line).context("Invalid ACP JSON message")?;
        ensure!(
            value.is_object() && value.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
            "Invalid ACP JSON-RPC envelope"
        );
        Ok(value)
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        loop {
            let message = self.read().await?;
            if let Some(method) = message.get("method") {
                let method = method.as_str().context("Invalid ACP method")?;
                if let Some(request_id) = message.get("id") {
                    ensure!(
                        request_id.is_string() || request_id.is_i64() || request_id.is_u64(),
                        "Invalid ACP request ID"
                    );
                    let response = if method == "session/request_permission" {
                        append_bounded(
                            &mut self.tools,
                            "[permission declined] Configure permissions in the official Antigravity runtime.\n",
                            self.text.len(),
                        )?;
                        json!({"jsonrpc":"2.0", "id":request_id,
                            "result":{"outcome":{"outcome":"cancelled"}}})
                    } else {
                        json!({"jsonrpc":"2.0", "id":request_id,
                            "error":{"code":-32601,"message":"Client method not supported"}})
                    };
                    self.send(response).await?;
                } else if method == "session/update" {
                    self.update(&message["params"])?;
                }
                continue;
            }
            ensure!(
                message.get("id") == Some(&json!(id)),
                "Unexpected ACP response ID"
            );
            if let Some(error) = message.get("error") {
                // Do not echo arbitrary server error data, which may include secrets.
                let code = error.get("code").and_then(Value::as_i64);
                bail!(
                    "ACP {method} failed (JSON-RPC code {code:?}). Check agy authentication and configuration"
                );
            }
            return message
                .get("result")
                .cloned()
                .context("ACP response omitted result");
        }
    }

    fn update(&mut self, params: &Value) -> Result<()> {
        if params.get("sessionId").and_then(Value::as_str) != self.session.as_deref()
            || self.session.is_none()
        {
            return Ok(());
        }
        let update = &params["update"];
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if update["content"]["type"] == "text" => {
                if let Some(text) = update["content"]["text"].as_str() {
                    append_bounded(&mut self.text, text, self.tools.len())?;
                }
            }
            Some("tool_call" | "tool_call_update") => {
                let title = update["title"]
                    .as_str()
                    .or_else(|| update["toolCallId"].as_str())
                    .unwrap_or("tool");
                let status = update["status"].as_str().unwrap_or("updated");
                append_bounded(
                    &mut self.tools,
                    &format!("[{status}] {title}\n"),
                    self.text.len(),
                )?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

    async fn receive(reader: &mut BufReader<ReadHalf<DuplexStream>>) -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn send(writer: &mut WriteHalf<DuplexStream>, value: Value) {
        writer
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn handshake_streaming_and_fail_closed_requests() {
        let (client, server) = tokio::io::duplex(4096);
        let (cr, cw) = tokio::io::split(client);
        let (sr, mut sw) = tokio::io::split(server);
        let server = tokio::spawn(async move {
            let mut sr = BufReader::new(sr);
            let init = receive(&mut sr).await;
            assert_eq!(init["method"], "initialize");
            assert_eq!(init["params"]["clientCapabilities"], json!({}));
            assert_eq!(init["params"]["protocolVersion"], 1);
            send(
                &mut sw,
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}),
            )
            .await;
            let new = receive(&mut sr).await;
            assert_eq!(new["params"], json!({"cwd":"/synthetic","mcpServers":[]}));
            send(
                &mut sw,
                json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}),
            )
            .await;
            let prompt = receive(&mut sr).await;
            assert_eq!(
                prompt["params"]["prompt"],
                json!([{"type":"text","text":"hello"}])
            );
            for method in [
                "session/request_permission",
                "fs/read_text_file",
                "terminal/create",
            ] {
                send(
                    &mut sw,
                    json!({"jsonrpc":"2.0","id":"server-id","method":method,"params":{}}),
                )
                .await;
                let response = receive(&mut sr).await;
                assert_eq!(response["id"], "server-id");
                if method == "session/request_permission" {
                    assert_eq!(
                        response["result"]["outcome"],
                        json!({"outcome":"cancelled"})
                    );
                } else {
                    assert_eq!(response["error"]["code"], -32601);
                }
            }
            for (session, update) in [
                (
                    "other",
                    json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"wrong"}}),
                ),
                (
                    "s",
                    json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"private"}}),
                ),
                (
                    "s",
                    json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Hi "}}),
                ),
                (
                    "s",
                    json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"there"}}),
                ),
                (
                    "s",
                    json!({"sessionUpdate":"tool_call","title":"Read","status":"completed"}),
                ),
            ] {
                send(&mut sw, json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":update}})).await;
            }
            send(
                &mut sw,
                json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}),
            )
            .await;
        });
        let output = exchange(cr, cw, "hello", "/synthetic").await.unwrap();
        assert_eq!(
            output,
            "Hi there\n\nTool activity:\n[permission declined] Configure permissions in the official Antigravity runtime.\n[completed] Read\n"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_oversized_unterminated_line() {
        let data = vec![b'x'; MAX_MESSAGE_BYTES + 1];
        let error = exchange(data.as_slice(), tokio::io::sink(), "hi", "/synthetic")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("size limit"));
    }

    #[tokio::test]
    async fn rejects_eof_malformed_wrong_id_and_protocol() {
        for data in [
            "",
            "not json\n",
            "{}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":999,\"result\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":2}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-1,\"data\":\"secret\"}}\n",
        ] {
            let error = exchange(data.as_bytes(), tokio::io::sink(), "hi", "/synthetic")
                .await
                .unwrap_err();
            assert!(!error.to_string().contains("secret"));
        }
    }

    #[test]
    fn output_bound_is_in_bytes_and_counts_tool_output() {
        let mut output = "x".repeat(MAX_OUTPUT_BYTES - 2);
        assert!(append_bounded(&mut output, "é", 0).is_ok());
        assert!(append_bounded(&mut output, "a", 0).is_err());
        assert!(append_bounded(&mut String::new(), "x", MAX_OUTPUT_BYTES).is_err());
    }

    #[tokio::test]
    async fn stalled_transport_can_be_cancelled() {
        let (client, _server) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client);
        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                exchange(reader, writer, "hi", "/synthetic")
            )
            .await
            .is_err()
        );
    }
}
