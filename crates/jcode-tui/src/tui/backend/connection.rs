use super::*;

impl RemoteConnection {
    pub async fn connect_with_startup(
        resume_session: Option<&str>,
        client_instance_id: Option<&str>,
        client_has_local_history: bool,
        history_base: Option<crate::protocol::HistoryBase>,
        allow_session_takeover: bool,
        remote_working_dir: Option<&str>,
        startup_accounts: Option<Arc<StartupAccounts>>,
    ) -> Result<Self> {
        let mut timing = crate::tui::cloud_latency::Span::new("connect");
        timing.operation("socket_connect");
        let connect_start = Instant::now();
        let socket_connect_start = Instant::now();
        let socket_path = server::socket_path();
        let stream = Stream::connect(&socket_path).await?;
        let socket_connect_ms = socket_connect_start.elapsed().as_millis();
        let (reader, writer) = stream.into_split();
        let quota_setup_start = Instant::now();
        // Quotas for headed clients belong to this daemon connection. Clear
        // previous/local snapshots before any startup account rows are drawn.
        let usage_generation = crate::usage::clear_remote_account_usage();
        if !crate::tui::is_ssh_remote() {
            Self::spawn_usage_hydration(move || {
                crate::usage::hydrate_remote_account_usage_for_generation(
                    &socket_path,
                    usage_generation,
                )
            });
        }

        let quota_setup_ms = quota_setup_start.elapsed().as_millis();
        let connection_setup_start = Instant::now();
        let mut conn = Self {
            reader: BufReader::new(reader),
            writer: Arc::new(Mutex::new(writer)),
            outbound: std::sync::Mutex::new(None),
            outbound_pending: Default::default(),
            _dummy_peer: None,
            session_id: None,
            cloud_authority: None,
            screen_feed: None,
            jarvis_tools_configured: false,
            local_tools_request: None,
            cloud_callbacks: Vec::new(),
            client_instance_id: client_instance_id.map(str::to_string),
            // Keep reattached turn Done distinct from bootstrap acknowledgments.
            next_request_id: (rand::random::<u64>() & ((1_u64 << 62) - 1)) | (1_u64 << 62),
            pending_runtime_commands: Default::default(),
            deferred_events: Default::default(),
            control_done_ids: Default::default(),
            request_timings: Default::default(),
            tool_diff: RemoteDiffTracker::default(),
            read_buffer: Vec::new(),
            read_buffer_scan_start: 0,
            #[cfg(test)]
            protocol_bytes_scanned: 0,
            has_loaded_history: false,
            server_accepts_focus: false,
            reported_focus: None,
            last_account_usage_poll: None,
            call_output_tokens_seen: 0,
        };

        let connection_setup_ms = connection_setup_start.elapsed().as_millis();
        timing.operation("ssh_ready");
        let ssh_ready_start = Instant::now();
        // The local SSH adapter accepts before OpenSSH authenticates. A Unix
        // connect/write alone must not reset reconnect backoff or show success.
        if crate::tui::is_ssh_remote() {
            conn.verify_ssh_ready(Duration::from_secs(35)).await?;
        }

        let ssh_ready_ms = ssh_ready_start.elapsed().as_millis();
        let startup = match &startup_accounts {
            Some(startup) => Some(
                conn.capture_startup_accounts(startup, resume_session)
                    .await?,
            ),
            None => None,
        };
        let subscribe_id = conn.next_request_id;
        // Subscribe to events
        timing.operation("subscribe");
        let subscribe_start = Instant::now();
        let (working_dir, selfdev) = crate::tui::subscribe_metadata(remote_working_dir);
        let resume_target = resume_session
            .filter(|session_id| {
                startup.is_some()
                    || crate::tui::is_ssh_remote()
                    || crate::session::session_exists(session_id)
                    || crate::session::has_reload_handoff(session_id)
            })
            .map(|session_id| session_id.to_string());
        conn.send_request(Request::Subscribe {
            system_prompt: None,
            tool_allowlist: None,
            supports_pdf_panels: false,
            supports_user_response: false,
            supports_server_failover: false,
            supports_turn_identity: true,
            id: conn.next_request_id,
            working_dir,
            selfdev,
            target_session_id: startup.as_ref().map_or_else(
                || resume_target.clone(),
                |(request, _, _)| request.target_session_id.clone(),
            ),
            client_instance_id: conn.client_instance_id.clone(),
            client_has_local_history: client_has_local_history && !crate::tui::is_ssh_remote(),
            history_base: subscribe_history_base(history_base, crate::tui::is_ssh_remote()),
            allow_session_takeover,
            crash_on_disconnect: false,
            continue_on_disconnect: crate::tui::is_ssh_remote(),
            terminal_env: if crate::tui::is_ssh_remote() {
                Vec::new()
            } else {
                crate::terminal_launch::snapshot_client_terminal_env()
            },
            client_name: None,
        })
        .await?;
        let subscribe_ms = subscribe_start.elapsed().as_millis();
        conn.next_request_id += 1;

        // If resuming a session, the target-aware Subscribe attaches directly to
        // that session and returns History, so avoid a second bootstrap request.
        timing.operation("bootstrap_request");
        let bootstrap_request_start = Instant::now();
        let mut bootstrap_request = "get_history";
        let history_id = if resume_target.is_none() {
            conn.next_request_id
        } else {
            subscribe_id
        };
        if resume_target.is_none() {
            conn.send_request(Request::GetHistory {
                id: conn.next_request_id,
            })
            .await?;
            conn.next_request_id += 1;
        } else {
            bootstrap_request = "subscribe_resume";
        }
        if let Some((request, session, bytes)) = startup {
            conn.finish_startup_accounts(
                &request,
                session.as_deref(),
                subscribe_id,
                history_id,
                bytes,
            )
            .await?;
        }
        // Avoid a reconnect/reload thundering herd: every headed client used to
        // request the full expanded model catalog immediately after attach. On
        // large OpenRouter catalogs this is ~800KB per client and can make many
        // TUI processes parse/render at once, which showed up as multi-second
        // draw stalls during scrolling. The TUI hydrates the persisted remote
        // catalog cache for normal `/model` use; explicit refresh paths still
        // request fresh catalog data when needed.
        if jcode_env::var_os("JCODE_REMOTE_BOOTSTRAP_MODEL_CATALOG").is_some() {
            conn.send_request(Request::GetModelCatalog {
                subscribe_usage_updates: true,
                id: conn.next_request_id,
            })
            .await?;
            conn.next_request_id += 1;
        }

        let bootstrap_request_ms = bootstrap_request_start.elapsed().as_millis();

        crate::logging::info(&format!(
            "[TIMING] remote connect: socket={}ms, quota_setup={}ms, connection_setup={}ms, ssh_ready={}ms, subscribe={}ms, bootstrap_request={}ms, total={}ms, resumed={}, request={}",
            socket_connect_ms,
            quota_setup_ms,
            connection_setup_ms,
            ssh_ready_ms,
            subscribe_ms,
            bootstrap_request_ms,
            connect_start.elapsed().as_millis(),
            resume_session.is_some(),
            bootstrap_request,
        ));

        timing.operation("complete");
        timing.finish("ok");
        Ok(conn)
    }
}
