//! Local simulation only. The helper must explicitly opt in before calling `run`.
//! One lifetime order: the two fixed filenames are independent idempotency keys
//! for the sender and merchant. Never rotate them, even if the catalog changes.
use anyhow::{Result, ensure};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};

pub const OFFER: &str =
    "shop.example|flat-stone-34-white|1|5900|0|531|6431|USD|home-demo|test-wallet|once";
const RESERVED: &str = "sandbox-shop-example.reserved";
const RECEIPT: &str = "sandbox-shop-example.receipt";

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Confirmed,
    AlreadyConfirmed,
    Unknown,
}

// Independent shop catalog, in integer cents. Recompute at dispatch.
fn catalog() -> String {
    let (price, shipping, tax) = (5900, 0, 531);
    let total = price + shipping + tax;
    format!(
        "shop.example|flat-stone-34-white|1|{price}|{shipping}|{tax}|{total}|USD|home-demo|test-wallet|once"
    )
}

struct Quote<'a> {
    terms: &'a str,
    deadline: Instant,
}

impl Quote<'_> {
    fn check(&self, merchant_terms: &str) -> Result<()> {
        // Exact equality pins every field, including delivery, method and mode.
        ensure!(
            self.terms == OFFER && self.terms == merchant_terms,
            "sandbox quote changed"
        );
        ensure!(Instant::now() < self.deadline, "sandbox quote expired");
        Ok(())
    }
}

// Publish complete bytes without replacing a winner. Sync the directory before
// proceeding: a reservation must survive a crash before dispatch can begin.
fn publish(state: &Path, key: &str, terms: &str) -> io::Result<bool> {
    let mut tmp = tempfile::Builder::new()
        .prefix(".sandbox-shop-example-")
        .tempfile_in(state)?;
    tmp.write_all(terms.as_bytes())?;
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(state.join(key)) {
        Ok(_) => {
            File::open(state)?.sync_all()?;
            Ok(true)
        }
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.error),
    }
}

fn status(state: &Path) -> Option<Status> {
    match fs::read(state.join(RECEIPT)) {
        Ok(bytes) if bytes == OFFER.as_bytes() => Some(Status::AlreadyConfirmed),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match fs::symlink_metadata(state.join(RESERVED)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                _ => Some(Status::Unknown),
            }
        }
        _ => Some(Status::Unknown),
    }
}

// The merchant's entire effect is inserting a single immutable receipt.
fn dispatch(state: &Path, quote: &Quote<'_>, current: &str) -> Result<Status> {
    quote.check(current)?;
    Ok(match publish(state, RECEIPT, quote.terms) {
        Ok(true) => Status::Confirmed,
        Ok(false) => status(state).unwrap_or(Status::Unknown),
        Err(_) => Status::Unknown,
    })
}

pub fn run(state: &Path, approve: impl FnOnce(&[u8], Instant) -> Result<()>) -> Result<Status> {
    // Serialize prompts too. Neither durable transition depends on this lock
    // for uniqueness. The OS releases it on close or process death.
    let lock = File::options()
        .create(true)
        .append(true)
        .open(state.join("sandbox-shop-example.lock"))?;
    match lock.try_lock() {
        Ok(()) => (),
        Err(fs::TryLockError::WouldBlock) => return Ok(status(state).unwrap_or(Status::Unknown)),
        Err(fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    if let Some(previous) = status(state) {
        return Ok(previous);
    }
    let quote = Quote {
        terms: OFFER,
        deadline: Instant::now() + Duration::from_secs(60),
    };
    quote.check(&catalog())?;
    approve(quote.terms.as_bytes(), quote.deadline)?;
    quote.check(&catalog())?;
    if !publish(state, RESERVED, quote.terms)? {
        return Ok(status(state).unwrap_or(Status::Unknown));
    }
    // From here on, even a crash before merchant acceptance consumes the slot.
    dispatch(state, &quote, &catalog())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reconcile(state: &Path) -> Status {
        run(state, |_, _| panic!("unexpected approval")).unwrap()
    }

    #[test]
    fn denial_then_exact_approval_and_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = dir.path();
        assert!(run(state, |_, _| anyhow::bail!("denied")).is_err());
        assert_eq!(status(state), None);
        let result = run(state, |bytes, deadline| {
            assert_eq!(bytes, b"shop.example|flat-stone-34-white|1|5900|0|531|6431|USD|home-demo|test-wallet|once");
            assert!(deadline > Instant::now());
            assert_eq!(reconcile(state), Status::Unknown);
            Ok(())
        })?;
        assert_eq!(result, Status::Confirmed);
        assert_eq!(reconcile(state), Status::AlreadyConfirmed);
        Ok(())
    }

    #[test]
    fn crash_before_dispatch_then_lost_receipt_reply() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = dir.path();
        assert!(publish(state, RESERVED, OFFER)?);
        assert!(!publish(state, RESERVED, "replacement")?);
        assert_eq!(fs::read_to_string(state.join(RESERVED))?, OFFER);
        assert_eq!(reconcile(state), Status::Unknown);
        assert!(!state.join(RECEIPT).exists());

        // Simulate acceptance by the original in-flight merchant, not a retry.
        let quote = Quote {
            terms: OFFER,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        assert_eq!(dispatch(state, &quote, &catalog())?, Status::Confirmed);
        assert_eq!(reconcile(state), Status::AlreadyConfirmed);
        assert_eq!(
            dispatch(state, &quote, &catalog())?,
            Status::AlreadyConfirmed
        );
        fs::write(state.join(RECEIPT), "truncated")?;
        assert_eq!(reconcile(state), Status::Unknown);
        assert_eq!(fs::read_to_string(state.join(RECEIPT))?, "truncated");
        Ok(())
    }

    #[test]
    fn changed_or_expired_terms_never_commit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let state = dir.path();
        assert!(publish(state, RESERVED, OFFER)?);
        let quote = Quote {
            terms: OFFER,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        for changed in [
            catalog().replace("5900", "6000").replace("6431", "6531"),
            catalog().replace("white", "black"),
        ] {
            assert!(dispatch(state, &quote, &changed).is_err());
            let substituted = Quote {
                terms: &changed,
                ..quote
            };
            assert!(dispatch(state, &substituted, &changed).is_err());
        }
        let stale = Quote {
            deadline: Instant::now(),
            ..quote
        };
        assert!(dispatch(state, &stale, &catalog()).is_err());
        assert!(!state.join(RECEIPT).exists());
        assert_eq!(reconcile(state), Status::Unknown);
        Ok(())
    }
}
