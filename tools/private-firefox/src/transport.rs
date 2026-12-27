//! Pinned, direct TLS. Enrollment and every new connection require proof of
//! possession of the phone key. No reusable login token or resumed session.
use crate::wire;
use anyhow::{Result, bail, ensure};
use aws_lc_rs::{
    digest,
    rand::{SecureRandom, SystemRandom},
    signature,
};
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const DOMAIN: &[u8] = b"Jcode Private Firefox v1\0";
const AUTH_TIME: Duration = Duration::from_secs(40);
const IO_TIME: Duration = Duration::from_secs(10);

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
    Ok(bytes)
}

pub fn digest(data: &[u8]) -> [u8; 32] {
    digest::digest(&digest::SHA256, data)
        .as_ref()
        .try_into()
        .expect("SHA-256")
}

pub fn tls_config(cert: &[u8], key: &[u8]) -> Result<Arc<ServerConfig>> {
    let mut cfg = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from(cert.to_vec())],
        PrivatePkcs8KeyDer::from(key.to_vec()).into(),
    )?;
    cfg.send_tls13_tickets = 0;
    cfg.max_early_data_size = 0;
    Ok(Arc::new(cfg))
}

/// A per-read timeout alone can be kept alive by dribbling bytes. Use one
/// monotonic deadline for all underlying TLS reads/writes per operation.
struct Socket {
    tcp: TcpStream,
    deadline: Instant,
}
impl Socket {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
}
impl Read for Socket {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(Some(self.remaining()?))?;
        self.tcp.read(data)
    }
}
impl Write for Socket {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(Some(self.remaining()?))?;
        self.tcp.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

pub struct Channel(StreamOwned<ServerConnection, Socket>);
impl Channel {
    pub fn accept(tcp: TcpStream, config: Arc<ServerConfig>, end: Instant) -> Result<Self> {
        tcp.set_nodelay(true)?;
        let mut sock = Socket {
            tcp,
            deadline: end.min(Instant::now() + Duration::from_secs(5)),
        };
        let mut tls = ServerConnection::new(config)?;
        tls.complete_io(&mut sock)?;
        Ok(Self(StreamOwned::new(tls, sock)))
    }
    pub fn send(&mut self, packet: &[u8], end: Instant) -> Result<()> {
        self.0.sock.deadline = end.min(Instant::now() + IO_TIME);
        self.0.sock.remaining()?;
        wire::write_packet(&mut self.0, packet)
    }
    pub fn receive(&mut self, end: Instant) -> Result<Zeroizing<Vec<u8>>> {
        // An authenticated user may be reading the protected review sheet.
        // Frame polls do not extend the human-input deadline.
        self.receive_by(end)
    }
    fn receive_by(&mut self, deadline: Instant) -> Result<Zeroizing<Vec<u8>>> {
        self.0.sock.deadline = deadline;
        let packet = wire::read_packet(&mut self.0)?;
        self.0.sock.remaining()?;
        Ok(packet)
    }
    pub fn authorize(&mut self, purpose: Purpose<'_>, end: Instant) -> Result<Vec<u8>> {
        let challenge = purpose.challenge()?;
        let deadline = end.min(Instant::now() + AUTH_TIME);
        self.send(&challenge, deadline)?;
        let reply = self.receive_by(deadline)?;
        purpose.verify(&challenge, &reply)
    }
}

pub enum Purpose<'a> {
    Pair {
        ticket: &'a [u8; 32],
    },
    Session {
        phone: &'a [u8],
    },
    /// Never a browser command or real wallet authorization. This purpose
    /// accepts only the built-in, immutable synthetic order.
    Sandbox {
        phone: &'a [u8],
    },
    Identity {
        phone: &'a [u8],
        seq: u32,
        host: &'a str,
    },
    AssignIdentity {
        phone: &'a [u8],
        seq: u32,
    },
    AssignCard {
        phone: &'a [u8],
        seq: u32,
    },
    Card {
        phone: &'a [u8],
        seq: u32,
        host: &'a str,
    },
}
impl Purpose<'_> {
    fn kind(&self) -> u8 {
        match self {
            Self::Pair { .. } => b'P',
            Self::Session { .. } => b'S',
            Self::Sandbox { .. } => b'Z',
            Self::Identity { .. } => b'D',
            Self::AssignIdentity { .. } => b'A',
            Self::Card { .. } => b'C',
            Self::AssignCard { .. } => b'B',
        }
    }
    fn challenge(&self) -> Result<Vec<u8>> {
        let mut msg = vec![self.kind()];
        msg.extend(random::<32>()?);
        if matches!(self, Self::Sandbox { .. }) {
            msg.extend_from_slice(crate::sandbox::OFFER.as_bytes());
        }
        let target = match self {
            Self::Card { seq, host, .. } | Self::Identity { seq, host, .. } => Some((seq, *host)),
            Self::AssignCard { seq, .. } | Self::AssignIdentity { seq, .. } => {
                Some((seq, wire::ADDONS))
            }
            _ => None,
        };
        if let Some((seq, site)) = target {
            msg.extend(seq.to_be_bytes());
            msg.extend(site.as_bytes());
        }
        Ok(msg)
    }
    fn verify(&self, challenge: &[u8], reply: &[u8]) -> Result<Vec<u8>> {
        let Some((&kind, body)) = reply.split_first() else {
            bail!("empty proof")
        };
        ensure!(
            kind == self.kind() && challenge.first() == Some(&kind),
            "wrong operation"
        );
        let (phone, extra, sig) = match self {
            Self::Pair { ticket } => {
                // Ticket and phone public key are both covered by the signature.
                let Some((enrollment, sig)) = body.split_first_chunk::<97>() else {
                    bail!("bad enrollment")
                };
                ensure!(bool::from(ticket.ct_eq(&enrollment[..32])), "wrong ticket");
                (&enrollment[32..], &enrollment[..], sig)
            }
            Self::Session { phone }
            | Self::Sandbox { phone }
            | Self::Identity { phone, .. }
            | Self::AssignIdentity { phone, .. }
            | Self::Card { phone, .. }
            | Self::AssignCard { phone, .. } => (*phone, &[][..], body),
        };
        ensure!(phone.len() == 65 && phone[0] == 4, "invalid phone key");
        let signed = Zeroizing::new([DOMAIN, challenge, extra].concat());
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, phone)
            .verify(&signed, sig)
            .map_err(|_| anyhow::anyhow!("invalid signature"))?;
        Ok(phone.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING as ALG, EcdsaKeyPair, KeyPair};

    #[test]
    fn fresh_device_proof_and_purpose_specific_consent() -> Result<()> {
        let rng = SystemRandom::new();
        let signer = EcdsaKeyPair::generate(&ALG).unwrap();
        let phone = signer.public_key().as_ref();
        let ticket = random::<32>()?;
        let pair = Purpose::Pair { ticket: &ticket };
        let proof = |challenge: &[u8], extra: &[u8]| {
            let payload = [DOMAIN, challenge, extra].concat();
            let sig = signer.sign(&rng, &payload).unwrap();
            [&challenge[..1], extra, sig.as_ref()].concat()
        };
        let c = pair.challenge()?;
        let mut enrollment = proof(&c, &[&ticket[..], phone].concat());
        assert_eq!(pair.verify(&c, &enrollment)?, phone);
        assert!(pair.verify(&pair.challenge()?, &enrollment).is_err());
        assert!(
            (Purpose::Pair { ticket: &[0; 32] })
                .verify(&c, &enrollment)
                .is_err()
        );
        enrollment[40] ^= 1;
        assert!(pair.verify(&c, &enrollment).is_err());
        let session = Purpose::Session { phone };
        let s = session.challenge()?;
        let authentication = proof(&s, &[]);
        assert_eq!(session.verify(&s, &authentication)?, phone);
        let order = Purpose::Sandbox { phone };
        let z = order.challenge()?;
        assert_eq!(z[0], b'Z');
        assert_eq!(&z[33..], crate::sandbox::OFFER.as_bytes());
        let consent = proof(&z, &[]);
        assert_eq!(order.verify(&z, &consent)?, phone);
        assert!(order.verify(&z, &authentication).is_err());
        assert!(order.verify(&order.challenge()?, &consent).is_err());
        let mut changed = z.clone();
        changed[34] ^= 1;
        assert!(order.verify(&z, &proof(&changed, &[])).is_err());
        assert!(
            session
                .verify(&session.challenge()?, &authentication)
                .is_err()
        );
        let host = "pay.example";
        let seq = 42;
        for (purpose, kind, target) in [
            (Purpose::Card { phone, seq, host }, b'C', host),
            (Purpose::Identity { phone, seq, host }, b'D', host),
            (Purpose::AssignCard { phone, seq }, b'B', wire::ADDONS),
            (Purpose::AssignIdentity { phone, seq }, b'A', wire::ADDONS),
        ] {
            let mut c = purpose.challenge()?;
            assert_eq!(c[0], kind);
            assert_eq!(&c[33..37], &seq.to_be_bytes());
            assert_eq!(&c[37..], target.as_bytes());
            let signature = proof(&c, &[]);
            assert_eq!(purpose.verify(&c, &signature)?, phone);
            assert!(purpose.verify(&c, &authentication).is_err());
            assert!(purpose.verify(&purpose.challenge()?, &signature).is_err());
            assert!(order.verify(&z, &signature).is_err());
            assert!(purpose.verify(&c, &consent).is_err());
            for other in *b"CDBAZ" {
                if other == kind {
                    continue;
                }
                // Even a correctly relabeled proof with identical nonce, frame
                // and destination must not authorize a different operation.
                let mut wrong = c.clone();
                wrong[0] = other;
                let mut reply = proof(&wrong, &[]);
                assert!(purpose.verify(&c, &reply).is_err());
                reply[0] = kind;
                assert!(purpose.verify(&c, &reply).is_err());
            }
            for i in [0, 5, 36, 37] {
                c[i] ^= 1;
                assert!(purpose.verify(&c, &signature).is_err());
                c[i] ^= 1;
            }
        }
        Ok(())
    }
}
