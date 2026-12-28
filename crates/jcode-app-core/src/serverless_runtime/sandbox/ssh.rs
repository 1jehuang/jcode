//! Only the authenticated broker supplies the endpoint and pin. No shell,
//! agent, known_hosts, user options, port forwarding or credentials in the guest.
use super::*;
use russh::keys::{PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use std::net::{Ipv4Addr, SocketAddrV4};

const COMMAND: &str = "jcode-sandbox-worker-v1";
const INVALID: &str = "Invalid sandbox endpoint.";

#[derive(serde::Deserialize)]
struct Ready {
    address: Ipv4Addr,
    user: String,
    port: u16,
    host_keys: Vec<String>,
}

struct Pin(PublicKey);
impl russh::client::Handler for Pin {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(
            matches!(key, PublicKeyOrCertificate::PublicKey {key, ..} if self.0.key_data() == key.key_data()),
        )
    }
}

impl Ready {
    fn validate(self) -> Result<(SocketAddrV4, Pin)> {
        let ip = self.address;
        let [a, b, c, _] = ip.octets();
        ensure!(
            self.user == "jcode"
                && self.port == 22
                && a != 0
                && a < 224
                && !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    (a, b, c),
                    (100, 64..=127, _) | (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _)
                ),
            INVALID
        );
        let [key] = self.host_keys.as_slice() else {
            bail!(INVALID)
        };
        ensure!(key.len() == 80 && key.starts_with("ssh-ed25519 "), INVALID);
        let pin = PublicKey::from_openssh(key).map_err(|_| anyhow::anyhow!(INVALID))?;
        ensure!(pin.algorithm() == Algorithm::Ed25519, INVALID);
        Ok((SocketAddrV4::new(ip, 22), Pin(pin)))
    }
}

async fn connect(address: SocketAddrV4, pin: Pin, key: Arc<PrivateKey>) -> Result<Box<dyn Stream>> {
    let config = Arc::new(russh::client::Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..Default::default()
    });
    let mut session = russh::client::connect(config, address, pin).await?;
    let auth = session
        .authenticate_publickey("jcode", PrivateKeyWithHashAlg::new(key, None))
        .await?;
    ensure!(auth.success(), "sandbox did not authorize the runtime");
    let channel = session.channel_open_session().await?;
    channel.exec(true, COMMAND).await?;
    // The owned channel keeps the session sender alive. Closing both halves
    // of the worker pump releases the channel and disconnects the transport.
    Ok(Box::new(channel.into_stream()))
}

pub(super) struct Guest;

#[cfg(test)]
pub(super) async fn fixture() -> Result<Box<dyn Stream>> {
    // The test harness creates a disposable key and an internal-only bridge.
    // Production admission must continue to reject such destinations.
    let ip: Ipv4Addr = std::env::var("JCODE_TEST_GUEST_IP")?.parse()?;
    ensure!(ip.is_private());
    let address = SocketAddrV4::new(ip, 22);
    let key = Arc::new(PrivateKey::from_openssh(std::fs::read(std::env::var(
        "JCODE_TEST_GUEST_KEY",
    )?)?)?);
    let pin = Pin(PublicKey::from_openssh(&std::env::var(
        "JCODE_TEST_GUEST_PIN",
    )?)?);
    ensure!(
        connect(address, Pin(key.public_key().clone()), key.clone())
            .await
            .is_err()
    );
    connect(address, pin, key).await
}

#[test]
fn broker_requires_one_public_endpoint_and_exact_ed25519_pin() {
    let key = PrivateKey::random(&mut rand10::rng(), Algorithm::Ed25519)
        .unwrap()
        .public_key()
        .to_openssh()
        .unwrap();
    let valid = json!({"address":"1.2.3.4", "user":"jcode", "port":22, "host_keys":[key]});
    let accepts = |v: Value| serde_json::from_value::<Ready>(v).is_ok_and(|r| r.validate().is_ok());
    assert!(accepts(valid.clone()));
    for address in [
        "localhost",
        "127.0.0.1",
        "0.0.0.0",
        "10.0.0.1",
        "169.254.169.254",
        "100.64.1.1",
        "192.0.2.10",
        "198.18.1.1",
        "224.0.0.1",
        "::1",
    ] {
        let mut response = valid.clone();
        response["address"] = address.into();
        assert!(!accepts(response));
    }
    for (field, value) in [
        ("user", json!("root")),
        ("port", json!(23)),
        ("host_keys", json!([])),
        ("host_keys", json!([key, key])),
        ("host_keys", json!(["bad"])),
    ] {
        let mut response = valid.clone();
        response[field] = value;
        assert!(!accepts(response));
    }
}
#[async_trait]
impl Connector for Guest {
    async fn open(
        &self,
        workspace: &MobileWorkspace,
        key: Arc<PrivateKey>,
    ) -> Result<(Box<dyn Stream>, [u8; 32], std::net::Ipv4Addr)> {
        use sha2::{Digest, Sha256};
        let public = key
            .public_key()
            .to_openssh()
            .context("Invalid sandbox device key")?;
        let ready = loop {
            if let Some(value) = workspace.admit(&public).await? {
                break value;
            }
            sleep(Duration::from_secs(2)).await;
        };
        let endpoint: Ready =
            serde_json::from_value(ready).map_err(|_| anyhow::anyhow!(INVALID))?;
        let (address, pin) = endpoint.validate()?;
        // The broker pins one host key for the lifetime of the guest. An SSH
        // reconnect is not a new guest, and this digest never leaves the ledger.
        let id = Sha256::new()
            .chain_update(workspace.session())
            .chain_update([0])
            .chain_update(pin.0.to_openssh()?)
            .finalize()
            .into();
        let stream = timeout(Duration::from_secs(20), connect(address, pin, key))
            .await
            .context("Sandbox connection timed out.")?
            .map_err(|_| {
                anyhow::anyhow!("Could not establish a verified connection to the sandbox.")
            })?;
        // Dedicated public IPv4 is also the task's outbound address. It stays
        // on this channel and is never copied into a checkpoint or the ledger.
        Ok((stream, id, *address.ip()))
    }
}
