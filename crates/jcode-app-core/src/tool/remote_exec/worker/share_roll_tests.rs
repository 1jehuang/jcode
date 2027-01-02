//! Real upgrades, control frames and worker calls on separate private listeners.
//! Only the authenticated account and the public route are fixtures.
use super::*;
use crate::tool::remote_exec::mobile_device::Pool;
use jcode_serverless::{
    SecretString, TenantId,
    auth_proxy::TenantGrantSigner,
    gateway::{GatewayHandlers, MOBILE_DEVICE_PATH, MobileDevice, ServerlessGateway},
};
use std::{cell::Cell, sync::Arc};
use tokio::time::sleep;

const OWNER: &str = "owner-a";
const CALL_LIMIT: Duration = Duration::from_secs(10);

struct Generation {
    gateway: ServerlessGateway,
    pool: Arc<Pool>,
}

impl Generation {
    async fn start(dir: PathBuf, signer: TenantGrantSigner) -> Result<Self> {
        let pool = Arc::new(Pool::default());
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse()?,
            dir,
            "http://127.0.0.1:1".into(),
            signer,
            GatewayHandlers {
                admin_token: Some(SecretString::new("fixture-admin")),
                account_verifier: Some(Arc::new(|account| {
                    Box::pin(async move {
                        ensure!(account == "fake-test-only");
                        TenantId::remote(OWNER)
                    })
                })),
                mobile_device: Some(pool.handler()),
                ..Default::default()
            },
        )
        .await?;
        Ok(Self { gateway, pool })
    }

    async fn drain(&self, client: &reqwest::Client, draining: bool) -> Result<()> {
        let action = if draining { "drain" } else { "undrain" };
        let result: serde_json::Value = client
            .post(format!("http://{}/v1/admin/{action}", self.gateway.addr()))
            .header("x-jcode-admin-token", "fixture-admin")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(result["draining"], draining);
        Ok(())
    }
}

#[tokio::test]
async fn owner_spans_two_rolls_and_rollback_without_moving_or_replaying_work() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(&fixture.account, LOGIN)?;
    fixture.enable()?;
    let (device, login) = fixture.install.authorize()?;
    let cwd = &fixture.install.home;
    let signer = TenantGrantSigner::new(SecretString::new("roll-fixture"));
    let owner = TenantId::remote(OWNER)?;
    let a = Generation::start(cwd.join("a"), signer.clone()).await?;
    let b = Generation::start(cwd.join("b"), signer.clone()).await?;
    let c = Generation::start(cwd.join("c"), signer.clone()).await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let front = Cell::new(a.gateway.addr());
    let attempts = Cell::new(0);
    let registrations = Cell::new(0);
    let worker = device.run(&login, async |link, token| {
        let number = attempts.get() + 1;
        attempts.set(number);
        assert!(
            number <= 5,
            "a draining registration chased the serving generation"
        );
        // A roll is NOT a receipt claim. Every generation starts with its own epoch.
        assert!(link.receipts.origin().is_none());
        let grant = signer.issue(&owner, "worker", 600);
        let mut request = http::upgrade(&client, link, &token, grant.expose().parse().unwrap())?
            .build()
            .unwrap();
        assert_eq!(request.headers()[MobileDevice::DRAIN_HEADER], "v1");
        assert_eq!(request.headers()[MobileDevice::RECEIPT_HEADER], "v1");
        *request.url_mut() = format!("http://{}{MOBILE_DEVICE_PATH}", front.get())
            .parse()
            .unwrap();
        let response = client.execute(request).await?;
        // During rollback C may announce its drain just before B announces
        // its restoration. A name conflict must not displace either socket.
        if response.status() == 409 {
            return Err(http::Failure::Conflict);
        }
        assert_eq!(response.status(), 101);
        registrations.set(registrations.get() + 1);
        assert_eq!(response.headers()[MobileDevice::DRAIN_HEADER], "v1");
        http::upgraded(response, link, SystemTime::now() + Duration::from_secs(600)).await
    });
    let call = |command: &str| {
        serde_json::from_value::<Frame>(json!({
            "type":"call", "name":"bash", "id":42, "message_id":"m", "tool_call_id":"once",
            "session_id":"owner-a::owner::turn", "working_dir":cwd,
            "input":{"command":command, "timeout":30000}
        }))
    };
    let pin = async |generation: &Generation| loop {
        if let Some(pair) = generation.pool.test_pin(&owner) {
            break pair;
        }
        sleep(Duration::from_millis(10)).await;
    };
    let exercise = async {
        let (old, selection) = pin(&a).await;
        let mut pending = old.submit(call("printf a >> starts; while [ ! -e finish ]; do sleep 0.02; done; printf original; exit 7")?)?;
        while !cwd.join("starts").exists() {
            sleep(Duration::from_millis(10)).await;
        }
        // The pending call alone must keep A alive, without a selection pin.
        drop(selection);
        front.set(b.gateway.addr());
        a.drain(&client, true).await?;
        let (middle, _pin) = pin(&b).await;
        // Reuse the same RPC number to detect cross-generation cancellation or delivery.
        let mut second = middle.submit(call("printf b >> starts; printf middle")?)?;
        assert!(
            matches!(second.recv(CALL_LIMIT).await?, Frame::Result { id:42, output, .. } if output.trim_end() == "middle")
        );
        front.set(c.gateway.addr());
        b.drain(&client, true).await?;
        let (new, latest_selection) = pin(&c).await;
        let mut third = new.submit(call("printf c >> starts; printf fresh")?)?;
        assert!(
            matches!(third.recv(CALL_LIMIT).await?, Frame::Result { id:42, output, .. } if output.trim_end() == "fresh")
        );
        // Rollback restores B before asking C to drain. B stays pinned throughout.
        b.drain(&client, false).await?;
        front.set(b.gateway.addr());
        c.drain(&client, true).await?;
        drop(latest_selection);
        fs::write(cwd.join("finish"), b"")?;
        assert!(
            matches!(pending.recv(CALL_LIMIT).await?, Frame::Result { id:42, output, metadata:Some(m), .. } if output.lines().next() == Some("original") && m["exit_code"] == 7)
        );
        while old.online() || new.online() {
            sleep(Duration::from_millis(20)).await;
        }
        let mut ping = middle.submit(Frame::EnvPing { id: 91 })?;
        assert!(matches!(
            ping.recv(CALL_LIMIT).await?,
            Frame::EnvPong { id: 91 }
        ));
        assert_eq!(fs::read(cwd.join("starts"))?, b"abc");
        assert_eq!(registrations.get(), 3);
        fs::remove_file(fixture.install.pin())?;
        Ok::<_, anyhow::Error>(())
    };
    let (stopped, verified) = timeout(Duration::from_secs(35), async {
        tokio::join!(worker, exercise)
    })
    .await?;
    verified?;
    assert_eq!(stopped.unwrap_err().to_string(), REVOKED);
    Ok(())
}
