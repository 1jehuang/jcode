use super::*;
const MAX_MESSAGE: usize = 1024 * 1024;

pub(super) struct Agent {
    // kill_on_drop applies even when cancellation interrupts a read or handshake.
    _child: Child,
    rpc: Rpc<ChildStdout, ChildStdin>,
    session: String,
    pub catalog: CatalogSnapshot,
    selected: String,
    model_option: Option<String>,
    legacy_models: bool,
}
impl Agent {
    pub async fn start(cwd: &std::path::Path) -> Result<Self> {
        let path = jcode_base::auth::antigravity::official_cli_path().context(
            "Official Antigravity CLI not found. Install agy or set JCODE_ANTIGRAVITY_CLI_PATH",
        )?;
        tokio::time::timeout(
            Duration::from_secs(30),
            Self::start_command(tokio::process::Command::new(path), cwd),
        )
        .await
        .context("Antigravity ACP startup timed out")?
    }
    pub(super) async fn start_command(
        mut command: tokio::process::Command,
        cwd: &std::path::Path,
    ) -> Result<Self> {
        let cwd = cwd
            .canonicalize()
            .context("Resolve Antigravity agent working directory")?;
        ensure!(
            cwd.is_dir(),
            "Antigravity agent working directory is not a directory"
        );
        let mut child = command
            .arg("acp")
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context(
                "Start official agy acp. Install Antigravity CLI and sign in with agy acp --login",
            )?;
        let mut rpc = Rpc::new(
            child.stdout.take().context("ACP stdout missing")?,
            child.stdin.take().context("ACP stdin missing")?,
        );
        let init = rpc.request("initialize", json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"jcode","version":env!("CARGO_PKG_VERSION")}}), None, None).await?;
        ensure!(
            init["protocolVersion"] == 1,
            "Unsupported ACP protocol version"
        );
        let result = rpc
            .request(
                "session/new",
                json!({"cwd":cwd.to_str().context("ACP cwd must be UTF-8")?,"mcpServers":[]}),
                None,
                None,
            )
            .await?;
        let session = result["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("ACP session/new omitted sessionId")?
            .to_owned();
        let (catalog, model_option) = catalog(&result)?;
        let selected = catalog.default_model_id.clone().unwrap_or_default();
        Ok(Self {
            _child: child,
            rpc,
            session,
            catalog,
            selected,
            model_option,
            legacy_models: result["models"].is_object(),
        })
    }
    pub async fn prompt(
        &mut self,
        model: &str,
        task: &str,
        tx: &mpsc::Sender<Result<StreamEvent>>,
    ) -> Result<()> {
        let model = if model == "default" {
            self.catalog
                .default_model_id
                .as_deref()
                .unwrap_or(&self.selected)
        } else {
            model
        }
        .to_owned();
        if model != self.selected {
            let (method, params) = if let Some(option) = &self.model_option {
                (
                    "session/set_config_option",
                    json!({"sessionId":self.session,"configId":option,"value":model}),
                )
            } else {
                ensure!(
                    self.legacy_models,
                    "This ACP agent did not advertise model switching"
                );
                (
                    "session/set_model",
                    json!({"sessionId":self.session,"modelId":model}),
                )
            };
            self.rpc
                .request(method, params, Some(&self.session), Some(tx))
                .await?;
            self.selected = model;
        }
        let result = self
            .rpc
            .request(
                "session/prompt",
                json!({"sessionId":self.session,"prompt":[{"type":"text","text":task}]}),
                Some(&self.session),
                Some(tx),
            )
            .await?;
        let stop = result["stopReason"]
            .as_str()
            .context("ACP prompt omitted stopReason")?;
        tx.send(Ok(StreamEvent::MessageEnd {
            stop_reason: Some(stop.into()),
        }))
        .await
        .context("ACP stream closed")?;
        Ok(())
    }
}

pub(super) fn catalog(result: &Value) -> Result<(CatalogSnapshot, Option<String>)> {
    let mut snapshot = CatalogSnapshot::default();
    let mut option_id = None;
    if let Some(models) = result["models"]["availableModels"].as_array() {
        snapshot.default_model_id = result["models"]["currentModelId"]
            .as_str()
            .map(str::to_owned);
        for model in models {
            let id = model["modelId"]
                .as_str()
                .context("ACP model omitted modelId")?;
            push_model(&mut snapshot, id, model["name"].as_str());
        }
    }
    if let Some(options) = result["configOptions"].as_array() {
        for option in options {
            if option["category"] == "model" || option["id"] == "model" {
                option_id = Some(
                    option["id"]
                        .as_str()
                        .context("ACP model config omitted id")?
                        .into(),
                );
                snapshot.default_model_id = option["currentValue"].as_str().map(str::to_owned);
                fn choices(snapshot: &mut CatalogSnapshot, options: &[Value]) -> Result<()> {
                    for choice in options {
                        if let Some(group) = choice["options"].as_array() {
                            choices(snapshot, group)?;
                        } else {
                            push_model(
                                snapshot,
                                choice["value"]
                                    .as_str()
                                    .context("ACP model choice omitted value")?,
                                choice["name"].as_str(),
                            );
                        }
                    }
                    Ok(())
                }
                choices(
                    &mut snapshot,
                    option["options"]
                        .as_array()
                        .context("ACP model config omitted options")?,
                )?;
            }
        }
    }
    Ok((snapshot, option_id))
}
fn push_model(snapshot: &mut CatalogSnapshot, id: &str, name: Option<&str>) {
    if id.is_empty() || snapshot.models.iter().any(|m| m.id == id) {
        return;
    }
    snapshot.models.push(CatalogModel {
        id: id.into(),
        display_name: name.map(str::to_owned),
        reset_time: None,
        tag_title: None,
        model_provider: None,
        max_tokens: None,
        max_output_tokens: None,
        recommended: false,
        available: true,
        remaining_fraction_milli: None,
    });
}

pub(super) struct Rpc<R, W> {
    reader: BufReader<R>,
    writer: W,
    next: u64,
}
impl<R: tokio::io::AsyncRead + Unpin, W: tokio::io::AsyncWrite + Unpin> Rpc<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: BufReader::new(reader),
            writer,
            next: 0,
        }
    }
    async fn send(&mut self, value: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&value)?;
        ensure!(
            bytes.len() <= MAX_MESSAGE,
            "ACP outgoing message exceeds size limit"
        );
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await?;
        self.writer.flush().await?;
        Ok(())
    }
    async fn read(&mut self) -> Result<Value> {
        let mut bytes = Vec::new();
        loop {
            let available = self.reader.fill_buf().await?;
            ensure!(!available.is_empty(), "ACP subprocess closed stdout");
            let n = available
                .iter()
                .position(|b| *b == b'\n')
                .map(|n| n + 1)
                .unwrap_or(available.len());
            ensure!(
                bytes.len().saturating_add(n) <= MAX_MESSAGE,
                "ACP incoming message exceeds size limit"
            );
            let done = available[n - 1] == b'\n';
            bytes.extend_from_slice(&available[..n]);
            self.reader.consume(n);
            if done {
                break;
            }
        }
        let value: Value = serde_json::from_slice(&bytes).context("Invalid ACP JSON")?;
        ensure!(value["jsonrpc"] == "2.0", "Invalid ACP JSON-RPC envelope");
        Ok(value)
    }
    pub async fn request(
        &mut self,
        method: &str,
        params: Value,
        session: Option<&str>,
        tx: Option<&mpsc::Sender<Result<StreamEvent>>>,
    ) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let message = self.read().await?;
            if let Some(method) = message["method"].as_str() {
                if let Some(id) = message.get("id") {
                    let response = if method == "session/request_permission" {
                        // Do not silently authorize destructive operations. agy settings
                        // govern automatic approvals, interactive approvals fail closed.
                        if let Some(tx) = tx {
                            tx.send(Ok(StreamEvent::StatusDetail { detail: "Antigravity permission request declined. Configure approvals in the official agy CLI settings".into() })).await.context("ACP stream closed")?;
                        }
                        json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}})
                    } else {
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Client method not supported"}})
                    };
                    self.send(response).await?;
                } else if method == "session/update"
                    && session.is_some()
                    && message["params"]["sessionId"].as_str() == session
                {
                    let update = &message["params"]["update"];
                    if matches!(
                        update["sessionUpdate"].as_str(),
                        Some("tool_call" | "tool_call_update")
                    ) {
                        if let Some(tx) = tx {
                            let title = update["title"]
                                .as_str()
                                .or_else(|| update["toolCallId"].as_str())
                                .unwrap_or("native tool");
                            let status = update["status"].as_str().unwrap_or("updated");
                            tx.send(Ok(StreamEvent::StatusDetail {
                                detail: format!("Antigravity: {title} ({status})"),
                            }))
                            .await
                            .context("ACP stream closed")?;
                        }
                    }
                    if update["sessionUpdate"] == "agent_message_chunk"
                        && update["content"]["type"] == "text"
                    {
                        if let (Some(tx), Some(text)) = (tx, update["content"]["text"].as_str()) {
                            tx.send(Ok(StreamEvent::TextDelta(text.into())))
                                .await
                                .context("ACP stream closed")?;
                        }
                    }
                }
                continue;
            }
            ensure!(
                message.get("id") == Some(&json!(id)),
                "Unexpected ACP response id"
            );
            if let Some(error) = message.get("error") {
                anyhow::bail!(
                    "ACP {method} failed (code {:?}). Check agy authentication and configuration",
                    error["code"].as_i64()
                );
            }
            return message
                .get("result")
                .cloned()
                .context("ACP response omitted result");
        }
    }
}
