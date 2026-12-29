//! A request's authority lives only in its own task. On restart an already
//! cleared, unclaimed item may still use the original hosted provider. No
//! bearer, GitHub permission or device/sandbox capability is ever restored.
use super::*;
use crate::TenantStore;
use std::sync::Weak;
use tokio::time::sleep;

/// Retirement uses active_turns == 0. Include the time spent waiting for a
/// predecessor, not only the period after the turn checkpoint is written.
struct DrainGuard(Arc<Mutex<GatewayMetrics>>);

impl Drop for DrainGuard {
    fn drop(&mut self) {
        let mut metrics = self.0.lock().unwrap_or_else(|e| e.into_inner());
        metrics.active_turns = metrics.active_turns.saturating_sub(1);
    }
}

impl Runtime {
    pub(super) fn start(
        self,
        tenant: TenantId,
        store: Store,
        owner: Owner,
        account: Option<Arc<SecretString>>,
        github: Option<github::Credentials>,
    ) {
        self.metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_turns += 1;
        let drain = DrainGuard(self.metrics.clone());
        tokio::spawn(async move {
            let _drain = drain;
            let _activity = self
                .metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .idle
                .track(tenant.as_key(), &store.session, true);
            let state = match self
                .run(tenant, &store, &owner.entry, account, github)
                .await
            {
                Ok(state) => state,
                Err(_) => {
                    // Don't log the body, parse error or account. An unreadable
                    // payload must not strand this FIFO or authorize a retry.
                    oplog::log("native inbox worker could not confirm delivery");
                    State::Failed
                }
            };
            if retire(store, owner, state).await.is_err() {
                oplog::log("native inbox receipt storage unavailable");
            }
        });
    }

    /// Scan only private queue manifests, never arbitrary session uploads.
    /// A live request owns a file lock even before returning 202, including
    /// across a rolling replacement. Only the unowned entries can be adopted.
    pub(in crate::gateway) fn recover(self) {
        tokio::task::spawn_blocking(move || {
            let Ok(tenants) = std::fs::read_dir(self.root.join("tenants")) else {
                return;
            };
            for dir in tenants
                .flatten()
                .filter(|d| d.file_type().is_ok_and(|t| t.is_dir()))
            {
                let Ok(tenant) = TenantId::remote(dir.file_name().to_string_lossy().into_owned())
                else {
                    continue;
                };
                let Ok(scoped) = TenantStore::for_tenant(&self.root, tenant.clone()) else {
                    continue;
                };
                let inbox = scoped.root().join("native-inbox");
                if !inbox.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    continue;
                }
                let Ok(files) = std::fs::read_dir(inbox) else {
                    continue;
                };
                for file in files
                    .flatten()
                    .filter(|f| f.file_type().is_ok_and(|t| t.is_file()))
                {
                    let name = file.file_name();
                    let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
                        continue;
                    };
                    let Ok(store) = Store::new(&scoped, id) else {
                        continue;
                    };
                    let Ok(owners) = store.recover() else {
                        oplog::log("native inbox unavailable during recovery");
                        continue;
                    };
                    for owner in owners {
                        self.clone()
                            .start(tenant.clone(), store.clone(), owner, None, None);
                    }
                }
            }
        });
    }

    async fn run(
        &self,
        tenant: TenantId,
        store: &Store,
        item: &store::Entry,
        account: Option<Arc<SecretString>>,
        github: Option<github::Credentials>,
    ) -> Result<State> {
        let session = &store.session;
        let turn = &item.turn;
        // A verified account can exchange for either hosted login. For this
        // route ONLY the session's own provider, never a caller-supplied model
        // or provider, may be used. Admission checks that pin again under lease.
        let mut ctx = TenantContext::hosted(
            tenant,
            &self.root,
            &self.proxy,
            &self.signer,
            &item.provider,
            FIXED_PROXY_GRANT_TTL_SECS,
        )?;
        ctx.grant_provider = Some(item.provider.clone());
        // The predecessor can finish during the network round trip itself.
        let mut waited = store.position(turn)? != Some(0) || observe::other_owner(&ctx, session)?;
        let mut checked = item.cleared_at;
        if let Some(account) = &account
            && self
                .wait_for_route(&ctx, session, account, item.expires)
                .await
        {
            let now = now_unix_s();
            let scoped = store.clone();
            let id = turn.clone();
            tokio::task::spawn_blocking(move || scoped.record_clearance(&id, now)).await??;
            checked = Some(now);
        }
        loop {
            match store.position(turn)? {
                Some(0) => break,
                Some(_) => {
                    waited = true;
                    sleep(Duration::from_millis(250)).await;
                }
                None => return Ok(State::Blocked),
            }
        }
        if let Some(state) = settled(&ctx, session, turn)? {
            Ok(state)
        } else if let Some(checked) = checked.filter(|_| now_unix_s() < item.expires) {
            let mut workspace = MobileWorkspace::inbox(
                &ctx,
                session,
                account
                    .as_ref()
                    .map(Arc::downgrade)
                    .unwrap_or_else(Weak::new),
                item.expires,
                Base::committed(item.parent.clone()),
            );
            let _git = github.map(|creds| creds.bind(&mut workspace));
            ctx.sandbox = Some(workspace);
            self.execute(&ctx, store, item, account.as_deref(), checked, waited)
                .await
        } else {
            Ok(State::Blocked)
        }
    }

    async fn execute(
        &self,
        ctx: &TenantContext,
        store: &Store,
        item: &store::Entry,
        account: Option<&SecretString>,
        checked: u64,
        mut waited: bool,
    ) -> Result<State> {
        let session = &store.session;
        let scoped = store.clone();
        let entry = item.clone();
        let data = tokio::task::spawn_blocking(move || scoped.body(&entry)).await??;
        let (id, mut req) = parse(&data, &item.provider).await?;
        ensure!(&id == session, "mismatched queued session");
        req.context
            .as_mut()
            .context("missing message")?
            .supports_inline_html = item.inline_html;
        let body = serde_json::to_vec(&req)?;
        drop(req);
        drop(data);
        loop {
            if now_unix_s() >= item.expires {
                return Ok(State::Blocked);
            }
            // Don't register a fake local owner while the prior generation is
            // working. Lease acquisition and exact revision validation inside
            // handle_live_turn are still authoritative if this read races.
            if observe::other_owner(ctx, session)?
                || ctx
                    .store()
                    .read_optional(format!("handoffs/{session}.json"))?
                    .is_some()
            {
                waited = true;
                sleep(Duration::from_millis(250)).await;
                continue;
            }
            // A previously clear relay may now have another computer delivery.
            // Never turn a long queue wait into permission to bypass it. A
            // restarted gateway has no bearer to extend this short clearance.
            let fresh = now_unix_s().checked_sub(checked).is_some_and(|age| age < 5);
            if !fresh || waited && account.is_some() {
                let Some(account) = account else {
                    return Ok(State::Blocked);
                };
                if !self
                    .wait_for_route(ctx, session, account, item.expires)
                    .await
                {
                    return Ok(State::Blocked);
                }
            }
            if now_unix_s() >= item.expires {
                return Ok(State::Blocked);
            }
            let result = turns::handle_live_turn(
                None,
                ctx,
                session,
                &body,
                Some(&item.turn),
                None,
                None,
                self.admission.clone(),
                Some(self.executor.clone()),
                None,
                None,
                true,
                false,
                Default::default(),
                None,
                self.metrics.clone(),
            )
            .await;
            if result.as_ref().is_err_and(|e| e.is::<turns::Busy>()) {
                waited = true;
                sleep(Duration::from_millis(250)).await;
                continue;
            }
            // Any other refusal, error, or uncertain result is terminal. Never
            // infer success from the returned HTTP status or retry a tool.
            return Ok(settled(ctx, session, &item.turn)?.unwrap_or(State::Blocked));
        }
    }

    // The caller is free to disconnect while a computer command is pending
    // or the API is unavailable. No retry ever issues a turn submission.
    async fn wait_for_route(
        &self,
        ctx: &TenantContext,
        session: &str,
        account: &SecretString,
        expires: u64,
    ) -> bool {
        let mut delay = 1;
        while now_unix_s() < expires {
            match self.check_route(ctx, session, account).await {
                Ok(allowed) => return allowed,
                Err(_) => {
                    sleep(Duration::from_secs(delay)).await;
                    delay = (delay * 2).min(15);
                }
            }
        }
        false
    }

    /// Replaces the phone's relay preflight. The computer is not a queue
    /// worker for this message. Its pending deliveries must still be honored.
    async fn check_route(
        &self,
        ctx: &TenantContext,
        session: &str,
        account: &SecretString,
    ) -> Result<bool> {
        #[cfg(test)]
        if let Some(check) = self.check {
            return check(account.expose(), session);
        }
        let client = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()?;
        let get = |path: String| {
            client
                .get(format!("https://api.jcode.sh/v1/{path}"))
                .bearer_auth(account.expose())
                .header("Cache-Control", "no-store")
                .send()
        };
        let (access, presence, slots) = tokio::join!(
            get("cloud/execution".into()),
            get(format!(
                "mobile/sessions/{session}?metadata=1&limit=1&after_seq=-1"
            )),
            mobile_http::vault_metadata(ctx, "providers"),
        );
        let (access, presence) = (access?, presence?);
        if [access.status(), presence.status()]
            .iter()
            .any(|status| matches!(status.as_u16(), 401 | 403 | 404))
        {
            return Ok(false);
        }
        let access = mobile_http::bounded_json(access.error_for_status()?).await?;
        let presence = mobile_http::limited_json(presence.error_for_status()?, 1024 * 1024).await?;
        let slots = slots?;
        let row = &presence["session"];
        if access["enabled"] != true
            || row["session_id"] != session
            || row["source"] != "local"
            || row["runtime"] != "serverless"
            || !slots["providers"].as_array().is_some_and(|slots| {
                slots
                    .iter()
                    .any(|p| p.as_str() == ctx.grant_provider.as_deref())
            })
        {
            return Ok(false);
        }
        ensure!(
            row["pending_delivery"] == false,
            "computer delivery pending"
        );
        Ok(true)
    }
}

/// Even an input rejected before reaching the head cannot retire out of
/// order. Only the committed parent, never a failed receipt, can unlock a
/// successor. Retry receipt persistence only, never the turn or any tool.
async fn retire(store: Store, owner: Owner, state: State) -> Result<()> {
    let mut retries = 0;
    loop {
        let result = match store.position(&owner.entry.turn) {
            Ok(None) => return Ok(()),
            Ok(Some(0)) => {
                let scoped = store.clone();
                let turn = owner.entry.turn.clone();
                tokio::task::spawn_blocking(move || scoped.finish(&turn, state)).await?
            }
            Ok(Some(_)) => {
                sleep(Duration::from_millis(250)).await;
                continue;
            }
            Err(error) => Err(error),
        };
        if result.is_ok() || retries >= 3 {
            return result;
        }
        retries += 1;
        sleep(Duration::from_secs(retries)).await;
    }
}

/// The checkpoint is written before any tool can have run. Even a crash
/// between that write and updating the inbox must never re-dispatch the UUID.
fn settled(ctx: &TenantContext, session: &str, turn: &str) -> Result<Option<State>> {
    let Some(cp) = checkpoint(ctx, session)? else {
        return Ok(Some(State::Blocked));
    };
    if let Some(seal) = cp.continuity.as_ref().filter(|s| s.turn_id == turn) {
        return Ok(Some(if seal.outcome == Outcome::Committed {
            State::Committed
        } else {
            State::Failed
        }));
    }
    if pending_turn(&cp) == Some(turn)
        || cp
            .recent_attempt_ids
            .iter()
            .any(|id| id.eq_ignore_ascii_case(turn))
    {
        let saved = turns::load_transcript(ctx, session)?;
        return Ok(Some(
            if saved
                .native_commits
                .iter()
                .any(|c| c.turn_id == turn && c.mobile)
            {
                State::Committed
            } else {
                State::Failed
            },
        ));
    }
    Ok(None)
}
