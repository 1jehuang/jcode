//! Outbound A2A JSON-RPC client. Discovery never expands the caller's trusted origin.
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, Response, Url, header, redirect};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const MAX_BYTES: usize = 8 * 1024 * 1024;
type Progress<'a> = dyn Fn(Value) + Send + Sync + 'a;

pub async fn request(
    endpoint: &str,
    token: Option<&str>,
    action: &str,
    message: Option<&str>,
    task_id: Option<&str>,
    context_id: Option<&str>,
    progress: &Progress<'_>,
) -> Result<Value> {
    let base = Url::parse(endpoint).context("Invalid A2A endpoint")?;
    ensure!(
        matches!(base.scheme(), "http" | "https")
            && base.username().is_empty()
            && base.password().is_none(),
        "Expected HTTP(S) endpoint without credentials"
    );
    let mut headers = header::HeaderMap::new();
    if let Some(token) = token {
        let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))?;
        auth.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, auth);
    }
    let client = Client::builder()
        .default_headers(headers)
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()?;
    let card_url = if base.path().ends_with(".json") {
        base.clone()
    } else {
        base.join("/.well-known/agent-card.json")?
    };
    let response = client
        .get(card_url.clone())
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    let card = read_json(response).await?;
    ensure!(card.is_object(), "Invalid A2A Agent Card");
    if action == "discover" {
        return Ok(redact(card, token));
    }
    let (url, v1) = interface(&card, &card_url)?;
    let (method, params) = match action {
        "send" | "stream" => {
            let text = message.context("A2A message required")?;
            let id = Uuid::new_v4().to_string();
            let mut msg = if v1 {
                json!({"messageId":id,"role":"ROLE_USER","parts":[{"text":text}]})
            } else {
                json!({"messageId":id,"kind":"message","role":"user","parts":[{"kind":"text","text":text}]})
            };
            if let Some(id) = task_id {
                msg["taskId"] = json!(id)
            }
            if let Some(id) = context_id {
                msg["contextId"] = json!(id)
            }
            let method = match (v1, action) {
                (true, "send") => "SendMessage",
                (true, _) => "SendStreamingMessage",
                (false, "send") => "message/send",
                (false, _) => "message/stream",
            };
            let mut params = json!({"message":msg});
            if !v1 && action == "send" {
                params["configuration"] = json!({"blocking":true})
            }
            (method, params)
        }
        "get" | "cancel" => {
            let id = task_id.context("A2A task ID required")?;
            let method = match (v1, action) {
                (true, "get") => "GetTask",
                (true, _) => "CancelTask",
                (false, "get") => "tasks/get",
                (false, _) => "tasks/cancel",
            };
            (method, json!({"id":id}))
        }
        _ => bail!("Unknown A2A action"),
    };
    let id = Uuid::new_v4().to_string();
    let response = client
        .post(url)
        .header("A2A-Version", if v1 { "1.0" } else { "0.3" })
        .header(
            header::ACCEPT,
            if action == "stream" {
                "text/event-stream, application/json"
            } else {
                "application/json"
            },
        )
        .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    if action == "stream"
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            })
    {
        return stream(response, &id, token, progress).await;
    }
    let result = rpc_result(read_json(response).await?, &id)?;
    snapshot(normalize(result, token))
}

fn interface(card: &Value, base: &Url) -> Result<(Url, bool)> {
    let mut candidates = Vec::new();
    if let Some(interfaces) = card["supportedInterfaces"].as_array() {
        for item in interfaces {
            if item["protocolBinding"] == "JSONRPC" {
                candidates.push((
                    &item["url"],
                    item["protocolVersion"].as_str().unwrap_or("1.0"),
                ));
            }
        }
    } else {
        let version = card["protocolVersion"].as_str().unwrap_or("0.3");
        if card["preferredTransport"].is_null() || card["preferredTransport"] == "JSONRPC" {
            candidates.push((&card["url"], version));
        }
        if let Some(items) = card["additionalInterfaces"].as_array() {
            for item in items {
                if item["transport"] == "JSONRPC" {
                    candidates.push((&item["url"], version));
                }
            }
        }
    }
    for (url, version) in candidates {
        let v1 = match version {
            "1.0" | "1.0.0" => true,
            "0.3" | "0.3.0" => false,
            _ => continue,
        };
        if let Some(url) = url
            .as_str()
            .filter(|s| !s.is_empty())
            .and_then(|s| base.join(s).ok())
            && url.origin() == base.origin()
            && url.username().is_empty()
            && url.password().is_none()
        {
            return Ok((url, v1));
        }
    }
    bail!("Agent Card has no supported same-origin A2A JSONRPC interface")
}

async fn chunk(response: &mut Response, remaining: &mut usize) -> Result<Option<Vec<u8>>> {
    ensure!(
        response.status().is_success(),
        "A2A HTTP {}",
        response.status()
    );
    let Some(bytes) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    else {
        return Ok(None);
    };
    *remaining = remaining
        .checked_sub(bytes.len())
        .context("A2A response too large")?;
    Ok(Some(bytes.to_vec()))
}
async fn read_json(mut response: Response) -> Result<Value> {
    let mut remaining = MAX_BYTES;
    let mut body = Vec::new();
    while let Some(bytes) = chunk(&mut response, &mut remaining).await? {
        body.extend(bytes)
    }
    Ok(serde_json::from_slice(&body)?)
}
fn rpc_result(mut envelope: Value, id: &str) -> Result<Value> {
    if let Some(error) = envelope.get("error") {
        bail!(
            "A2A JSON-RPC error {}",
            error["code"].as_i64().unwrap_or_default()
        )
    }
    ensure!(
        envelope["jsonrpc"] == "2.0" && envelope["id"] == id,
        "Invalid A2A JSON-RPC response"
    );
    envelope
        .get_mut("result")
        .map(Value::take)
        .context("Missing A2A result")
}
fn redact(mut value: Value, token: Option<&str>) -> Value {
    let Some(secret) = token.filter(|s| !s.is_empty()) else {
        return value;
    };
    match &mut value {
        Value::String(text) if text.contains(secret) => *text = text.replace(secret, "[REDACTED]"),
        Value::Array(items) => {
            for item in items {
                *item = redact(item.take(), token);
            }
        }
        Value::Object(map) => {
            for (key, item) in std::mem::take(map) {
                map.insert(key.replace(secret, "[REDACTED]"), redact(item, token));
            }
        }
        _ => {}
    }
    value
}

// Both protocol versions expose the same event shape to the caller.
fn normalize(mut result: Value, token: Option<&str>) -> Value {
    for key in ["task", "message", "statusUpdate", "artifactUpdate"] {
        if result[key].is_object() {
            result = result[key].take();
            break;
        }
    }
    if let Some(state) = result["status"]["state"].as_str() {
        result["status"]["state"] = json!(
            state
                .trim_start_matches("TASK_STATE_")
                .to_ascii_lowercase()
                .replace('_', "-")
        );
    }
    redact(result, token)
}

fn snapshot(result: Value) -> Result<Value> {
    ensure!(
        (result["id"].is_string() && result["status"]["state"].is_string())
            || result["parts"].is_array(),
        "Expected A2A Task or Message"
    );
    Ok(result)
}

async fn stream(
    mut response: Response,
    id: &str,
    token: Option<&str>,
    progress: &Progress<'_>,
) -> Result<Value> {
    let mut remaining = MAX_BYTES;
    let mut task = Value::Null;
    let mut line = Vec::new();
    let mut data = Vec::new();
    while let Some(bytes) = chunk(&mut response, &mut remaining).await? {
        for byte in bytes {
            if byte != b'\n' {
                line.push(byte);
                continue;
            }
            let field = line.strip_suffix(b"\r").unwrap_or(&line);
            if let Some(value) = field.strip_prefix(b"data:") {
                data.extend_from_slice(value);
                data.push(b'\n');
            } else if field.is_empty() && !data.is_empty() {
                let event = rpc_result(serde_json::from_slice(&data)?, id)?;
                data.clear();
                let event = normalize(event, token);
                progress(event.clone());
                if apply_event(&mut task, event)? {
                    return Ok(task);
                }
            }
            line.clear();
        }
    }
    bail!("A2A stream closed before a final result")
}

fn apply_event(task: &mut Value, update: Value) -> Result<bool> {
    if update["taskId"].is_string()
        && (update["status"].is_object() || update["artifact"].is_object())
    {
        if task.is_null() {
            *task = json!({"id":update["taskId"],"contextId":update["contextId"]})
        }
        ensure!(task["id"] == update["taskId"], "A2A stream changed task ID");
        if update["status"].is_object() {
            task["status"] = update["status"].clone();
            if update["final"] == true {
                return Ok(true);
            }
        } else {
            let artifact = &update["artifact"];
            if task["artifacts"].is_null() {
                task["artifacts"] = json!([])
            }
            let artifacts = task["artifacts"]
                .as_array_mut()
                .context("Invalid artifacts")?;
            if let Some(old) = artifacts
                .iter_mut()
                .find(|old| old["artifactId"] == artifact["artifactId"])
            {
                if update["append"] == true {
                    old["parts"]
                        .as_array_mut()
                        .context("Invalid parts")?
                        .extend(
                            artifact["parts"]
                                .as_array()
                                .context("Missing parts")?
                                .iter()
                                .cloned(),
                        )
                } else {
                    *old = artifact.clone()
                }
            } else {
                artifacts.push(artifact.clone())
            }
        }
    } else {
        *task = snapshot(update)?;
    }
    let state = task["status"]["state"].as_str().unwrap_or_default();
    Ok(task["parts"].is_array()
        || matches!(
            state,
            "completed" | "canceled" | "failed" | "rejected" | "input-required" | "auth-required"
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    #[test]
    fn reject_untrusted_routes_and_invalid_responses() {
        let base = Url::parse("https://example.org").unwrap();
        for url in [
            "https://other.example/",
            "http://example.org",
            "https://example.org:8080",
            "https://user@example.org",
        ] {
            assert!(interface(&json!({"url":url}), &base).is_err());
        }
        assert!(rpc_result(json!({"jsonrpc":"2.0","id":"wrong","result":{}}), "id").is_err());
        let err = rpc_result(json!({"error":{"code":-1,"message":"sensitive"}}), "id").unwrap_err();
        assert!(!err.to_string().contains("sensitive"));
    }

    #[test]
    fn sanitize_nested_echoes() {
        let event = normalize(
            json!({"artifactUpdate":{"artifact":{"parts":[{"text":"Bearer secret"}],"metadata":{"secret":"secret"}}}}),
            Some("secret"),
        );
        assert!(event["artifact"].is_object());
        assert!(!event.to_string().contains("secret"));
    }

    #[test]
    fn legacy_updates_append_parts_and_keep_context() {
        let mut task = Value::Null;
        for text in ["a", "b"] {
            assert!(!apply_event(&mut task,json!({"kind":"artifact-update","taskId":"t","contextId":"c","artifact":{"artifactId":"out","parts":[{"text":text}]},"append":text=="b"})).unwrap());
        }
        assert!(apply_event(&mut task,json!({"kind":"status-update","taskId":"t","status":{"state":"input-required"},"final":true})).unwrap());
        assert_eq!(task["contextId"], "c");
        assert_eq!(task["artifacts"][0]["parts"][1]["text"], "b");
    }

    #[tokio::test]
    async fn discover_and_call_both_bindings() {
        for (action, method) in [
            ("send", "message/send"),
            ("stream", "SendStreamingMessage"),
            ("get", "GetTask"),
            ("cancel", "tasks/cancel"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let legacy = method.contains('/');
                for discovery in [true, false] {
                    let (sock, _) = listener.accept().await.unwrap();
                    let mut socket = BufReader::new(sock);
                    let mut headers = String::new();
                    while !headers.ends_with("\r\n\r\n") {
                        assert!(socket.read_line(&mut headers).await.unwrap() > 0);
                    }
                    let headers = headers.to_ascii_lowercase();
                    assert!(headers.contains("authorization: bearer example\r\n"));
                    let mut mime = "application/json";
                    let body = if discovery {
                        assert!(headers.starts_with("get /.well-known/agent-card.json "));
                        if legacy {json!({"protocolVersion":"0.3.0","url":"/rpc"})} else {json!({"supportedInterfaces":[{"protocolVersion":"1.0","protocolBinding":"JSONRPC","url":"/rpc"}]})}.to_string()
                    } else {
                        assert!(headers.starts_with("post /rpc "));
                        let len = headers
                            .lines()
                            .find_map(|s| s.strip_prefix("content-length: "))
                            .unwrap()
                            .parse()
                            .unwrap();
                        let mut bytes = vec![0; len];
                        socket.read_exact(&mut bytes).await.unwrap();
                        let rpc: Value = serde_json::from_slice(&bytes).unwrap();
                        assert_eq!(rpc["method"], method);
                        let wrap =
                            |result: Value| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                        let task = json!({"id":"t","contextId":"c","status":{"state":"working"}});
                        match action {
                            "stream" => {
                                mime = "text/event-stream";
                                assert_eq!(rpc["params"]["message"]["role"], "ROLE_USER");
                                format!(
                                    ": ping\r\n\r\ndata: {}\r\n\r\ndata: {}\n\n",
                                    wrap(json!({"task":task})),
                                    wrap(
                                        json!({"statusUpdate":{"taskId":"t","status":{"state":"TASK_STATE_COMPLETED"}}})
                                    )
                                )
                            }
                            "send" => {
                                assert_eq!(rpc["params"]["message"]["parts"][0]["kind"], "text");
                                wrap(json!({"kind":"message","parts":[{"text":"ok"}]})).to_string()
                            }
                            _ => {
                                assert_eq!(rpc["params"]["id"], "t");
                                wrap(task).to_string()
                            }
                        }
                    };
                    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                }
            });
            let count = AtomicUsize::new(0);
            let result = request(
                &base,
                Some("example"),
                action,
                Some("hello"),
                Some("t"),
                Some("c"),
                &|event| {
                    assert!(event["status"]["state"].is_string());
                    count.fetch_add(1, Ordering::Relaxed);
                },
            )
            .await
            .unwrap();
            server.await.unwrap();
            match action {
                "stream" => {
                    assert_eq!(count.load(Ordering::Relaxed), 2);
                    assert_eq!(result["status"]["state"], "completed")
                }
                "send" => assert_eq!(result["parts"][0]["text"], "ok"),
                _ => assert_eq!(result["id"], "t"),
            }
        }
    }
}
