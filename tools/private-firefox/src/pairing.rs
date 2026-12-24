//! Enrollment runs interactively under the protected account. A normal serve
//! process has no pairing endpoint. Neither the QR nor its ticket go via chat.
use crate::transport::{self, Channel, Purpose};
use crate::wire;
use anyhow::{Context, Result, ensure};
use qrcode::{QrCode, render::unicode::Dense1x2};
use serde::{Deserialize, Serialize};
use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{self, IsTerminal, Write},
    net::{SocketAddrV4, TcpListener, TcpStream},
    os::unix::fs::MetadataExt,
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const IDENTITY: &str = "pairing.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    address: SocketAddrV4,
    cert: Vec<u8>,
    key: Vec<u8>,
    pub phone: Vec<u8>,
}
impl Drop for Pairing {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

fn listen(addr: SocketAddrV4) -> Result<TcpListener> {
    ensure!(
        wire::local(*addr.ip()) && addr.port() >= 1024,
        "choose a private LAN or VPN IPv4 address and port >=1024"
    );
    TcpListener::bind(addr).context("private browser cannot listen here")
}

impl Pairing {
    pub fn load(state: &Path) -> Result<Self> {
        let file = state.join(IDENTITY);
        let info = fs::symlink_metadata(&file)
            .context("no pairing; pair from your trusted console first")?;
        ensure!(
            info.is_file()
                && info.mode() & 0o077 == 0
                && info.uid() == rustix::process::getuid().as_raw()
                && info.len() < 16384,
            "unsafe pairing file"
        );
        let raw = Zeroizing::new(fs::read(file)?);
        let pairing: Self =
            serde_json::from_slice(&raw).map_err(|_| anyhow::anyhow!("invalid pairing file"))?;
        ensure!(
            pairing.phone.len() == 65 && pairing.phone.first() == Some(&4),
            "invalid phone identity"
        );
        Ok(pairing)
    }
    pub fn listener(&self) -> Result<(TcpListener, Arc<rustls::ServerConfig>)> {
        Ok((
            listen(self.address)?,
            transport::tls_config(&self.cert, &self.key)?,
        ))
    }
    fn save(&self, state: &Path) -> Result<()> {
        let path = state.join(IDENTITY);
        let mut file = tempfile::NamedTempFile::new_in(state)?;
        let data = Zeroizing::new(serde_json::to_vec(self)?);
        file.write_all(&data)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        File::open(state)?.sync_all()?;
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(&mut s, "{b:02x}").expect("write hex")
    }
    s
}

pub fn unpair(state: &Path) -> Result<()> {
    ensure!(io::stdout().is_terminal(), "unpair from a trusted terminal");
    fs::remove_file(state.join(IDENTITY)).context("no pairing to revoke")?;
    println!("Phone revoked. Firefox profile retained.");
    Ok(())
}

struct EnrollmentScreen;
impl Drop for EnrollmentScreen {
    fn drop(&mut self) {
        let _ = write!(io::stdout(), "\x1b[0m\x1b[?1049l");
        let _ = io::stdout().flush();
    }
}

pub fn pair(state: &Path, address: SocketAddrV4) -> Result<()> {
    ensure!(
        io::stdout().is_terminal() && io::stdin().is_terminal(),
        "pair on a trusted interactive terminal, not through Jcode"
    );
    ensure!(
        !state.join(IDENTITY).try_exists()?,
        "already paired; stop the service and unpair first"
    );
    let keys = rcgen::generate_simple_self_signed(vec![address.ip().to_string()])?;
    let mut pairing = Pairing {
        address,
        cert: keys.cert.der().to_vec(),
        key: keys.signing_key.serialize_der(),
        phone: Vec::new(),
    };
    let (listener, config) = pairing.listener()?;
    listener.set_nonblocking(true)?;
    let ticket = Zeroizing::new(transport::random::<32>()?);
    let text = Zeroizing::new(format!(
        "jpf1:{}:{}:{}",
        address,
        hex(&transport::digest(&pairing.cert)),
        hex(&ticket[..])
    ));
    let qr = QrCode::new(text.as_bytes())?;
    let image = Zeroizing::new(qr.render::<Dense1x2>().build());
    let end = Instant::now() + Duration::from_secs(120);
    let screen = EnrollmentScreen;
    print!(
        "\x1b[?1049h\x1b[H\x1b[2JScan in Jcode Mobile > Settings > Private Firefox. Verify {address}.\nOne phone only. Expires in 2 minutes. Never share this code.\n\x1b[30;47m{}\x1b[0m\n",
        image.as_str()
    );
    io::stdout().flush()?;
    while Instant::now() < end {
        let (socket, source) = match listener.accept() {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        if !matches!(source.ip(),std::net::IpAddr::V4(ip) if wire::local(ip)) {
            continue;
        }
        let Ok((mut channel, phone)) = enroll(socket, config.clone(), &ticket, end) else {
            continue;
        };
        ensure!(Instant::now() < end, "pairing expired");
        pairing.phone = phone;
        pairing.save(state)?;
        drop(screen);
        channel
            .send(b"K", Instant::now() + Duration::from_secs(3))
            .context("paired but acknowledgment lost; unpair on this computer before retrying")?;
        println!("Phone paired. Start the private Firefox service.");
        return Ok(());
    }
    anyhow::bail!("pairing expired")
}

fn enroll(
    tcp: TcpStream,
    config: Arc<rustls::ServerConfig>,
    ticket: &[u8; 32],
    end: Instant,
) -> Result<(Channel, Vec<u8>)> {
    tcp.set_nonblocking(false)?;
    let mut conn = Channel::accept(tcp, config, end)?;
    let phone = conn.authorize(Purpose::Pair { ticket }, end)?;
    Ok((conn, phone))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn refuse_duplicate_pairing_and_loose_permissions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let value = Pairing {
            address: "10.0.0.1:3889".parse()?,
            cert: vec![],
            key: vec![9; 32],
            phone: vec![4; 65],
        };
        value.save(dir.path())?;
        assert!(value.save(dir.path()).is_err());
        assert_eq!(Pairing::load(dir.path())?.address, value.address);
        fs::set_permissions(dir.path().join(IDENTITY), fs::Permissions::from_mode(0o640))?;
        assert!(Pairing::load(dir.path()).is_err());
        assert!(listen("0.0.0.0:3309".parse()?).is_err());
        assert!(listen("10.0.0.1:443".parse()?).is_err());
        Ok(())
    }
}
