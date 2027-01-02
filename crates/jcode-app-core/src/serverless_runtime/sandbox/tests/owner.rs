//! Real account verification flow, gateway, agent, env tool, workspace
//! transport and local files. The provider and account identities are fixtures.
use super::*;
use jcode_serverless::gateway::{CAP_ENV_SANDBOX_V1, CAPABILITIES_HEADER, DeviceScope};
use std::net::SocketAddr;
use tokio_util::task::AbortOnDropHandle;

mod drain;
mod receipt;

const A: &str = "owner-a";
const B: &str = "owner-aa";
const NATIVE: &str = "session_otter_1770000000000_00aabbccdeeff099";
const OWNER_SELECTOR: &str = "owner:laptop";

type Step = (&'static str, Value);
fn list() -> Step {
    ("env", json!({"action":"list"}))
}
fn switch(name: &str) -> Step {
    ("env", json!({"action":"switch", "name":name}))
}
fn wait(name: &str) -> Step {
    (
        "env",
        json!({"action":"wait", "name":name, "timeout_seconds":1}),
    )
}
fn read() -> Step {
    ("read", json!({"file_path":"marker"}))
}
fn write() -> Step {
    ("write", json!({"file_path":"proof", "content":"confirmed"}))
}

struct Harness {
    root: tempfile::TempDir,
    signer: TenantGrantSigner,
    gateway: jcode_serverless::gateway::ServerlessGateway,
    driver: Arc<native::Driver>,
    guest: Arc<Fixture>,
    http: reqwest::Client,
}

impl Harness {
    async fn start() -> Result<Self> {
        Self::with_verifier(Arc::new(|value| {
            Box::pin(async move {
                let id = value
                    .strip_prefix("account-")
                    .context("not a fixture account")?;
                ensure!(matches!(id, A | B));
                TenantId::remote(id)
            })
        }))
        .await
    }

    async fn with_verifier(verify: jcode_serverless::gateway::AccountVerifier) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let signer = TenantGrantSigner::new(SecretString::new("owner-test-only"));
        let driver = Arc::new(native::Driver {
            capture_history: true,
            ..Default::default()
        });
        let provider = driver.clone();
        let guest = Arc::new(Fixture::default());
        let gateway = super::super::super::start_gateway_with(
            "127.0.0.1:0".parse()?,
            root.path().join("store"),
            "http://127.0.0.1:1".into(),
            signer.clone(),
            Arc::new(move |_, _| Ok(provider.clone())),
            verify,
            Arc::new(Pool {
                connector: guest.clone(),
                ..Default::default()
            }),
        )
        .await?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            root,
            signer,
            gateway,
            driver,
            guest,
            http,
        })
    }

    fn addr(&self) -> SocketAddr {
        self.gateway.addr()
    }

    async fn publish(
        &self,
        tenant: &'static str,
        label: &str,
    ) -> Result<AbortOnDropHandle<Result<()>>> {
        let dir = self.root.path().join(label);
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join("marker"), format!("marker-from-{label}"))?;
        let cwd = dir
            .canonicalize()?
            .to_str()
            .context("non-UTF8 fixture")?
            .to_owned();
        let scope = DeviceScope::Owner.as_str();
        let socket = timeout(Duration::from_secs(4), async {
            loop {
                let (code, stream) = devices::register(
                    self.addr(),
                    &self.signer,
                    tenant,
                    scope,
                    "laptop",
                    &cwd,
                    180,
                )
                .await?;
                if code == 101 {
                    return Ok::<_, anyhow::Error>(stream);
                }
                ensure!(code == 409, "unexpected upgrade: {code}");
                tokio::task::yield_now().await;
            }
        })
        .await??;
        Ok(AbortOnDropHandle::new(tokio::spawn(async move {
            remote_exec::serve_test_share(socket, tenant, scope, &cwd).await
        })))
    }

    fn request(&self, tenant: &str, path: &str) -> reqwest::RequestBuilder {
        self.request_for(tenant, path, 180)
    }

    fn request_for(&self, tenant: &str, path: &str, seconds: u64) -> reqwest::RequestBuilder {
        let grant = self
            .signer
            .issue(&TenantId::remote(tenant).unwrap(), "anthropic", seconds);
        self.http
            .post(format!("http://{}/v1/{path}", self.addr()))
            .header(GRANT_HEADER, grant.expose())
    }

    async fn create(&self, tenant: &str) -> Result<String> {
        let reply: Value = self
            .request(tenant, "mobile/cloud")
            .json(&json!({"req":"create_session"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(reply["event"]["session"]["session_id"]
            .as_str()
            .context("no mobile ID")?
            .into())
    }

    fn plan(&self, steps: Vec<Step>) -> usize {
        self.driver.observed.lock().unwrap().clear();
        self.driver.steps.lock().unwrap().extend(steps);
        self.driver.serial.load(Ordering::SeqCst)
    }

    fn receipts(&self, start: usize) -> Result<Vec<String>> {
        ensure!(self.driver.steps.lock().unwrap().is_empty());
        let observed = self.driver.observed.lock().unwrap();
        let history: Value = serde_json::from_str(observed.last().context("no model input")?)?;
        // Tool numbers are one-based in the test script. A reminder may follow
        // a receipt, so look it up by the original call ID, not its position.
        let mut replies = vec![String::new()];
        for i in start..self.driver.serial.load(Ordering::SeqCst) {
            replies.push(native::receipt(&history, &format!("route_{i}")).to_owned());
        }
        Ok(replies)
    }

    async fn turn(
        &self,
        tenant: &str,
        id: &str,
        verified: bool,
        steps: Vec<Step>,
    ) -> Result<(String, Vec<String>)> {
        self.turn_for(tenant, id, verified, steps, 180).await
    }

    async fn turn_for(
        &self,
        tenant: &str,
        id: &str,
        verified: bool,
        steps: Vec<Step>,
        seconds: u64,
    ) -> Result<(String, Vec<String>)> {
        let start = self.plan(steps);
        let (turn, text) = self.turn_stream(tenant, id, verified, seconds).await?;
        ensure!(
            text.contains("200 OK") && text.contains("done") && !text.contains("account-owner-"),
            "{text}"
        );
        Ok((turn, self.receipts(start)?))
    }

    async fn turn_stream(
        &self,
        tenant: &str,
        id: &str,
        verified: bool,
        seconds: u64,
    ) -> Result<(String, String)> {
        let turn = uuid::Uuid::new_v4().to_string();
        let mut req = if id.starts_with("session_exec-") {
            self.request_for(tenant, "mobile/turn", seconds)
                .json(&json!({"req":"send_message","session_id":id,"content":"Check my files"}))
        } else {
            let mut native = self.request_for(tenant, &format!("sessions/{id}/turn"), seconds);
            if verified {
                native = native.header(
                    CAPABILITIES_HEADER,
                    format!("turns.v1,{CAP_ENV_SANDBOX_V1}"),
                );
            }
            native.json(&json!({"provider":"anthropic","prompt":"Check my files"}))
        };
        if verified {
            req = req.bearer_auth(format!("account-{tenant}"));
        }
        let text = req
            .header(TURN_ID_HEADER, &turn)
            .header(STREAM_TURN_HEADER, "1")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok((turn, text))
    }

    async fn continuation(
        &self,
        tenant: &str,
        id: &str,
        revision: &str,
        steps: Vec<Step>,
    ) -> Result<Vec<String>> {
        let start = self.plan(steps);
        let phone = uuid::Uuid::new_v4().to_string();
        let accepted = self
            .request(tenant, "mobile/native-turn")
            .header(TURN_ID_HEADER, &phone)
            .header(CAPABILITIES_HEADER, "native.continuity.v1")
            .bearer_auth(format!("account-{tenant}"))
            .json(
                &json!({"session_id":id,"revision":revision,"content":"Check my files from here"}),
            )
            .send()
            .await?;
        ensure!(
            accepted.status() == 202,
            "continuation: {}",
            accepted.status()
        );
        let grant = self
            .signer
            .issue(&TenantId::remote(tenant)?, "anthropic", 120);
        timeout(Duration::from_secs(12), async {
            loop {
                let status: Value = self
                    .http
                    .get(format!(
                        "http://{}/v1/sessions/{id}/continuity",
                        self.addr()
                    ))
                    .header(GRANT_HEADER, grant.expose())
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                if status["state"] == "ready" {
                    ensure!(status["revision"] == phone, "{status}");
                    return self.receipts(start);
                }
                ensure!(status["active_turn_id"] == phone, "{status}");
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?
    }
}

#[tokio::test]
async fn laptop_requires_the_same_verified_account_even_with_identical_names_and_session_ids()
-> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let h = Harness::start().await?;
    let _a = h.publish(A, "first").await?;
    let chat = h.create(A).await?;
    let other = h.create(A).await?;
    let foreign = h.create(B).await?;
    // Holding A's valid grant with B's bearer (or the reverse) is not ownership.
    for (tenant, bearer, id) in [(A, B, &chat), (B, A, &foreign)] {
        let response = h
            .request(tenant, "mobile/turn")
            .bearer_auth(format!("account-{bearer}"))
            .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
            .json(&json!({"req":"send_message","session_id":id,"content":"test"}))
            .send()
            .await?;
        assert_eq!(response.status(), 403);
    }
    let (_, denied) = h
        .turn(
            B,
            &foreign,
            true,
            vec![list(), wait("laptop"), switch("laptop"), write()],
        )
        .await?;
    assert!(!denied[1].contains("laptop: online"));
    assert!(denied[2].contains("unavailable"));
    assert!(denied[4].contains("No execution environment"), "{denied:?}");
    assert!(!h.root.path().join("first/proof").exists());
    let (_, legacy) = h
        .turn(A, NATIVE, false, vec![list(), switch(OWNER_SELECTOR)])
        .await?;
    assert!(!legacy[1].contains(OWNER_SELECTOR));
    assert!(!legacy[2].contains("Switched to"));
    let (_, denied) = h
        .turn(
            B,
            NATIVE,
            true,
            vec![list(), switch(OWNER_SELECTOR), write()],
        )
        .await?;
    assert!(!denied[1].contains(OWNER_SELECTOR));
    assert!(denied[2].contains("unavailable"));
    assert!(!h.root.path().join("first/proof").exists());
    // No per-chat handshake: the same enrollment works for both owner chats.
    for id in [&chat, &other] {
        let (_, seen) = h
            .turn(
                A,
                id,
                true,
                vec![list(), wait("laptop"), read(), switch("laptop"), read()],
            )
            .await?;
        assert!(
            seen[1].contains("owner-enrolled") && !seen[1].contains("jcode server share"),
            "{seen:?}"
        );
        assert!(seen[2].contains("laptop is online"));
        assert!(seen[3].contains("No execution environment"));
        assert!(seen[5].contains("marker-from-first"));
    }
    let _b = h.publish(B, "second").await?;
    for (tenant, id, selector, marker, forbidden) in [
        (B, foreign.as_str(), "laptop", "second", "first"),
        (A, NATIVE, OWNER_SELECTOR, "first", "second"),
        (B, NATIVE, OWNER_SELECTOR, "second", "first"),
    ] {
        let (_, seen) = h
            .turn(
                tenant,
                id,
                true,
                vec![list(), switch(selector), read(), write()],
            )
            .await?;
        assert!(
            seen[1].contains(selector) && seen[3].contains(&format!("marker-from-{marker}")),
            "{seen:?}"
        );
        assert!(!seen.join(" ").contains(&format!("marker-from-{forbidden}")));
        let proof = h.root.path().join(marker).join("proof");
        assert_eq!(std::fs::read_to_string(&proof)?, "confirmed");
        std::fs::remove_file(proof)?;
        assert!(!h.root.path().join(forbidden).join("proof").exists());
    }
    assert_eq!(h.guest.opens.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn status_distinguishes_owner_and_native_namesakes_without_switching() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let h = Harness::start().await?;
    let _owner = h.publish(A, "private").await?;
    let scope = TenantId::remote(A)?.session_key(NATIVE);
    let calls = Arc::new(AtomicUsize::new(0));
    let native = native::laptop(&scope, calls.clone()).await;
    let status = |name: &str| ("env", json!({"action":"status","name":name}));
    let (_, seen) = h
        .turn(
            A,
            NATIVE,
            true,
            vec![
                status(OWNER_SELECTOR),
                read(),
                switch(OWNER_SELECTOR),
                status("laptop"),
                read(),
            ],
        )
        .await?;
    for expected in [
        "- owner:laptop: online",
        "CPU:",
        "RAM:",
        "Disk:",
        "Jcode link",
    ] {
        assert!(seen[1].contains(expected), "{seen:?}");
    }
    assert!(!seen[1].contains("- laptop"));
    assert!(seen[2].contains("device-output"), "{seen:?}");
    assert!(
        seen[4].contains("- laptop") && !seen[4].contains(OWNER_SELECTOR),
        "{seen:?}"
    );
    assert!(seen[5].contains("marker-from-private"), "{seen:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (_, denied) = h
        .turn(B, NATIVE, true, vec![status(OWNER_SELECTOR)])
        .await?;
    assert!(
        denied[1].contains("not available") && !denied[1].contains("CPU:"),
        "{denied:?}"
    );
    assert_eq!(h.guest.opens.load(Ordering::SeqCst), 0);
    native.abort();
    remote_exec::unregister_session_worker(&scope).await;
    Ok(())
}

#[tokio::test]
async fn continuation_needs_its_own_switch_and_never_inherits_all_chats() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let h = Harness::start().await?;
    let _owner = h.publish(A, "private").await?;
    let (code, mobile) =
        devices::register(h.addr(), &h.signer, A, "*", "phone-only", "/tmp", 120).await?;
    assert_eq!(code, 101);
    let (revision, native) = h
        .turn(
            A,
            NATIVE,
            true,
            vec![list(), switch(OWNER_SELECTOR), read()],
        )
        .await?;
    assert!(native[1].contains(OWNER_SELECTOR) && !native[1].contains("phone-only"));
    assert!(native[3].contains("marker-from-private"));
    let phone = h
        .continuation(
            A,
            NATIVE,
            &revision,
            vec![
                list(),
                read(),
                switch("phone-only"),
                read(),
                switch("laptop"),
                read(),
            ],
        )
        .await?;
    assert!(
        phone[1].contains("laptop: online") && !phone[1].contains("phone-only"),
        "{phone:?}"
    );
    assert!(
        phone[2].contains("not run") && phone[4].contains("not run"),
        "{phone:?}"
    );
    assert!(phone[3].contains("unavailable"));
    assert!(phone[6].contains("marker-from-private"));
    assert_eq!(
        mobile.try_read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    // Exact same native ID under a second tenant. Neither the inventory nor
    // any earlier tenant's conversation, results or active selection follows.
    let (other, _) = h.turn(B, NATIVE, true, vec![list()]).await?;
    let denied = h
        .continuation(B, NATIVE, &other, vec![list(), switch("laptop"), write()])
        .await?;
    assert!(
        denied[1].contains("no device access") && denied[2].contains("no device access"),
        "{denied:?}"
    );
    assert!(
        !h.driver
            .observed
            .lock()
            .unwrap()
            .join("")
            .contains("marker-from-private")
    );
    assert!(!h.root.path().join("private/proof").exists());
    assert_eq!(h.guest.opens.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn replacement_cannot_take_over_a_choice_or_fall_back_to_a_namesake() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let h = Harness::start().await?;
    let old = h.publish(A, "old").await?;
    let _foreign = h.publish(B, "unrelated").await?;
    let scope = TenantId::remote(A)?.session_key(NATIVE);
    let calls = Arc::new(AtomicUsize::new(0));
    let native = native::laptop(&scope, calls.clone()).await;
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    *h.driver.before_list.lock().unwrap() = Some(gate.clone());
    let replace = async {
        gate.wait().await;
        let child = format!("gateway-swarm:::{}", uuid::Uuid::new_v4());
        assert!(remote_exec::bind_swarm_child(&scope, &child).is_err());
        assert!(!remote_exec::list_envs(&scope).iter().any(|e| e.active));
        assert_eq!(
            remote_exec::selected_worker_usage(&scope, Some("origin")).await,
            (Some("laptop".into()), Some(false))
        );
        drop(old);
        let new = h.publish(A, "new").await?;
        gate.wait().await;
        Ok::<_, anyhow::Error>(new)
    };
    let act = h.turn(
        A,
        NATIVE,
        true,
        vec![
            switch(OWNER_SELECTOR),
            read(),
            list(),
            write(),
            wait(OWNER_SELECTOR),
            read(),
            switch(OWNER_SELECTOR),
            read(),
            switch("owner:missing"),
            write(),
            switch("laptop"),
            read(),
        ],
    );
    let ((_, seen), _new) = timeout(Duration::from_secs(14), async {
        tokio::try_join!(act, replace)
    })
    .await??;
    assert!(seen[2].contains("marker-from-old"), "{seen:?}");
    assert!(
        seen[3].contains("selected connection lost") && seen[3].contains("owner:laptop: online"),
        "{seen:?}"
    );
    for i in [4, 6, 9, 10] {
        assert!(seen[i].contains("unavailable"), "{seen:?}");
    }
    assert!(seen[5].contains("owner:laptop is online"));
    assert!(seen[8].contains("marker-from-new"));
    assert!(seen[12].contains("device-output"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(h.guest.opens.load(Ordering::SeqCst), 0);
    for path in ["old", "new", "unrelated"] {
        assert!(!h.root.path().join(path).join("proof").exists());
    }
    native.abort();
    remote_exec::unregister_session_worker(&scope).await;
    Ok(())
}

#[tokio::test]
async fn renewal_keeps_the_same_selected_laptop_on_native_and_mobile_turns() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for mobile in [true, false] {
        exercise_renewal(mobile, true).await?;
    }
    Ok(())
}

#[tokio::test]
async fn denied_renewal_closes_an_active_choice_even_on_a_live_socket() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    exercise_renewal(false, false).await
}

async fn exercise_renewal(mobile: bool, allow: bool) -> Result<()> {
    let release = Arc::new(tokio::sync::Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let h = Harness::with_verifier(Arc::new({
        let checks = calls.clone();
        let release = release.clone();
        move |value| {
            let check = checks.fetch_add(1, Ordering::SeqCst);
            let release = release.clone();
            Box::pin(async move {
                ensure!(value == format!("account-{A}"));
                // One socket registration, one turn admission, then renewal.
                // Let the selected device serve a read before account denial.
                if check == 2 && !allow {
                    release.notified().await;
                    anyhow::bail!("fixture account revoked");
                }
                TenantId::remote(A)
            })
        }
    }))
    .await?;
    let _owner = h.publish(A, "live").await?;
    let (session, selector) = if mobile {
        (h.create(A).await?, "laptop")
    } else {
        (NATIVE.to_owned(), OWNER_SELECTOR)
    };
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    *h.driver.before_list.lock().unwrap() = Some(gate.clone());
    let expire = async {
        gate.wait().await;
        release.notify_one();
        sleep(Duration::from_secs(4)).await;
        gate.wait().await;
        Ok::<_, anyhow::Error>(())
    };
    let act = h.turn_for(
        A,
        &session,
        true,
        vec![switch(selector), read(), list(), write()],
        4,
    );
    let ((_, seen), ()) = timeout(Duration::from_secs(12), async {
        tokio::try_join!(act, expire)
    })
    .await??;
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(seen[2].contains("marker-from-live"), "{seen:?}");
    let proof = h.root.path().join("live/proof");
    if allow {
        assert!(
            seen[3].contains(&format!("{selector} (active): online")),
            "{seen:?}"
        );
        assert_eq!(std::fs::read_to_string(proof)?, "confirmed");
    } else {
        assert!(!seen[3].contains("laptop (active)"));
        assert!(seen[4].contains("unavailable"), "{seen:?}");
        assert!(!proof.exists());
    }
    // A valid renewal is not a sticky selection for a subsequent turn.
    let (_, fresh) = h
        .turn(
            A,
            &session,
            true,
            vec![list(), read(), switch(selector), read()],
        )
        .await?;
    assert!(fresh[1].contains(&format!("{selector}: online")));
    assert!(fresh[2].contains("not run"), "{fresh:?}");
    assert!(fresh[4].contains("marker-from-live"));
    Ok(())
}
