//! A provider may outlive a turn. Only the metered future owns its issuer.
use super::{CredentialTransport, SecretString, TenantContext};
use crate::auth_proxy::TenantGrantSigner;
use crate::gateway::TurnExecutor;
use anyhow::{Context, Result};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::time::Instant;

// Auth Proxy authenticates the headers before reading the body or awaiting
// vault/refresh I/O. A grant only needs to reach that check, not span a turn.
const LOOKUP_TTL_SECS: u64 = 5 * 60;

type Issue = Box<dyn Fn(u64) -> SecretString + Send + Sync>;
type Access = Mutex<Option<Issue>>;

struct Lease(Arc<Access>);

impl Lease {
    fn new(issue: impl Fn(u64) -> SecretString + Send + Sync + 'static) -> Self {
        Self(Arc::new(Mutex::new(Some(Box::new(issue)))))
    }

    fn fixed(token: SecretString) -> Self {
        Self::new(move |_| token.clone())
    }

    fn grant(&self) -> ProxyGrant {
        ProxyGrant(Source::Metered(Arc::downgrade(&self.0)))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // A simultaneous Weak::upgrade must not keep the issuer alive.
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

#[derive(Clone, Debug)]
enum Source {
    Fixed(SecretString),
    Metered(Weak<Access>),
}

/// Fixed outside the executor. Inside it, clones cannot extend authorization.
#[derive(Clone, Debug)]
pub struct ProxyGrant(Source);

impl From<SecretString> for ProxyGrant {
    fn from(token: SecretString) -> Self {
        Self(Source::Fixed(token))
    }
}

impl ProxyGrant {
    /// Obtain a grant immediately before sending one Auth Proxy request.
    pub fn current(&self) -> Result<SecretString> {
        self.issue(LOOKUP_TTL_SECS)
    }

    fn issue(&self, ttl: u64) -> Result<SecretString> {
        match &self.0 {
            Source::Fixed(token) => Ok(token.clone()),
            Source::Metered(access) => {
                const ENDED: &str = "auth proxy access ended";
                let access = access.upgrade().context(ENDED)?;
                // A poisoned issuer cannot authorize another lookup.
                let issuer = access.lock().map_err(|_| anyhow::anyhow!(ENDED))?;
                let issue = issuer.as_ref().context(ENDED)?;
                Ok(issue(ttl))
            }
        }
    }

    /// Ordinary forks copy the weak handle. Only an explicitly staged swarm
    /// fork can substitute a child lease, and only for its exact parent.
    pub fn for_fork(&self) -> Self {
        if let Source::Metered(access) = &self.0
            && let Ok(child) = WORKER_FORK.try_with(|(parent, child)| {
                if access.ptr_eq(parent) || access.ptr_eq(child) {
                    child.clone()
                } else {
                    Weak::new()
                }
            })
        {
            return Self(Source::Metered(child));
        }
        self.clone()
    }
}

tokio::task_local! { static WORKER_FORK: (Weak<Access>, Weak<Access>); }

/// A detached worker gets one fixed token, never a signer. It can be activated
/// once, only while charging the parent tenant for the worker's execution.
pub struct WorkerGrant {
    ctx: TenantContext,
    staged: Option<(Weak<Access>, SecretString)>,
    deadline: Instant,
}

impl WorkerGrant {
    pub const TIMEOUT: Duration = Duration::from_secs(3600);

    /// Setup and scheduling consume the same budget as execution. Never start
    /// billing for an expired launch or poll work after a stalled reservation.
    pub async fn meter<T>(self, work: impl Future<Output = Result<T>>) -> Result<T> {
        const TIMED_OUT: &str = "worker timed out";
        let deadline = self.deadline;
        anyhow::ensure!(Instant::now() < deadline, TIMED_OUT);
        let metered = crate::gateway::meter_worker(&self.ctx, async {
            anyhow::ensure!(Instant::now() < deadline, TIMED_OUT);
            let Some((parent, token)) = self.staged else {
                return work.await;
            };
            let lease = Lease::fixed(token);
            WORKER_FORK
                .scope((parent, Arc::downgrade(&lease.0)), work)
                .await
        });
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => anyhow::bail!(TIMED_OUT),
            result = metered => result,
        }
    }
}

impl TenantContext {
    /// Called only after admission and the first usage reservation, including
    /// on boot. An older handoff has no verified scope and cannot renew.
    pub(crate) fn with_turn_grants(
        executor: TurnExecutor,
        signer: TenantGrantSigner,
    ) -> TurnExecutor {
        Arc::new(move |mut ctx, session, request| {
            let executor = executor.clone();
            let signer = signer.clone();
            Box::pin(async move {
                let tenant = ctx.tenant_id().clone();
                let CredentialTransport::AuthProxy { grant, .. } = &mut ctx.transport else {
                    return executor(ctx, session, request).await;
                };
                let lease = match ctx.grant_provider.take() {
                    Some(provider) => Lease::new(move |ttl| signer.issue(&tenant, &provider, ttl)),
                    None => Lease::fixed(grant.current()?),
                };
                *grant = lease.grant();
                executor(ctx, session, request).await
            })
        })
    }

    /// Stage before committing the launch, while the parent is still live.
    pub fn stage_worker_grant(&self) -> Result<WorkerGrant> {
        let deadline = Instant::now() + WorkerGrant::TIMEOUT;
        let staged = if let CredentialTransport::AuthProxy { grant, .. } = &self.transport
            && let Source::Metered(access) = &grant.0
        {
            // The proxy's wall-clock margin never extends the worker deadline.
            let token = grant.issue(WorkerGrant::TIMEOUT.as_secs() + 60)?;
            Some((access.clone(), token))
        } else {
            None
        };
        Ok(WorkerGrant {
            ctx: self.clone(),
            staged,
            deadline,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TenantId;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test(start_paused = true)]
    async fn worker_deadline_includes_delay_before_the_first_poll() -> Result<()> {
        let root = tempfile::tempdir()?;
        // Local execution shares the timeout but has no wall-clock usage ledger.
        let ctx = TenantContext::local(root.path().to_owned());
        let start = Instant::now();
        let staged = ctx.stage_worker_grant()?;
        tokio::time::advance(Duration::from_secs(3599)).await;
        let mut started = false;
        let error = staged
            .meter(async {
                started = true;
                tokio::time::sleep(Duration::from_secs(2)).await;
                Ok(())
            })
            .await
            .unwrap_err();
        assert!(started);
        assert_eq!(error.to_string(), "worker timed out");
        assert!((Duration::from_secs(3600)..Duration::from_secs(3601)).contains(&start.elapsed()));

        // A real staged child that lost its whole budget must not even open
        // a usage reservation, much less activate its fixed grant.
        let mut ctx = TenantContext::remote(
            TenantId::remote("late-worker")?,
            root.path(),
            "unused",
            SecretString::new("bootstrap"),
        )?;
        let owner = Lease::fixed(SecretString::new("staged"));
        let CredentialTransport::AuthProxy { grant, .. } = &mut ctx.transport else {
            unreachable!()
        };
        *grant = owner.grant();
        let staged = ctx.stage_worker_grant()?;
        drop(owner);
        tokio::time::advance(Duration::from_secs(3600)).await;
        let error = staged
            .meter::<()>(async { panic!("expired worker started") })
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "worker timed out");
        assert!(
            ctx.store()
                .read_optional("serverless-usage/usage.json")?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn lookup_after_the_last_valid_second_does_not_reuse_the_expired_grant() -> Result<()> {
        let signer = TenantGrantSigner::new(SecretString::new("clock-test"));
        // AuthProxy uses wall time. Only repeat the observation if the test
        // thread was descheduled across a boundary, never retry a proxy call.
        for _ in 0..3 {
            let tenant = TenantId::remote("alice")?;
            let issuer = signer.clone();
            let first = AtomicBool::new(true);
            let owner = Lease::new(move |ttl| {
                let ttl = if first.swap(false, Ordering::Relaxed) {
                    0
                } else {
                    ttl
                };
                issuer.issue(&tenant, "openai#2", ttl)
            });
            let grant = owner.grant();
            let old = grant.current()?;
            let Ok((tenant, slot, expiry)) = signer.verify_with_expiry(old.expose()) else {
                continue;
            };
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
            if now.as_secs() != expiry {
                continue;
            }
            tokio::time::sleep(Duration::from_secs(expiry + 1) - now).await;
            let old_result = signer.verify(old.expose());
            let fresh = signer.verify_with_expiry(grant.current()?.expose())?;
            if SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() != expiry + 1 {
                continue;
            }
            assert_eq!(old_result.unwrap_err().to_string(), "tenant grant expired");
            assert_eq!(fresh, (tenant, slot, expiry + 1 + 300));
            return Ok(());
        }
        anyhow::bail!("missed the real AuthProxy expiry boundary")
    }

    #[tokio::test]
    async fn long_turn_and_detached_worker_have_separate_grant_lifetimes() -> Result<()> {
        let signer = TenantGrantSigner::new(SecretString::new("test-issuer"));
        let other = TenantGrantSigner::new(SecretString::new("unrelated-issuer"));
        let tenant = TenantId::remote("tenant-a")?;
        let root = tempfile::tempdir()?;
        let mut ctx = TenantContext::hosted(
            tenant.clone(),
            root.path(),
            "unused",
            &signer,
            "openai#2",
            60,
        )?;
        // Inject elapsed time at issuance without changing Auth Proxy's clock
        // or waiting a day. Check against the signed absolute expirations.
        let clock = Arc::new(AtomicU64::new(0));
        let age = clock.clone();
        let issuer = signer.clone();
        let owner = Lease::new(move |ttl| {
            issuer.issue(&tenant, "openai#2", ttl + age.load(Ordering::Relaxed))
        });
        let CredentialTransport::AuthProxy { grant, .. } = &mut ctx.transport else {
            unreachable!()
        };
        *grant = owner.grant();
        let fork = grant.for_fork();
        let claims = |token: SecretString| -> Result<u64> {
            assert!(other.verify(token.expose()).is_err());
            let (tenant, slot, expires) = signer.verify_with_expiry(token.expose())?;
            assert_eq!((tenant.as_str(), slot.as_str()), ("tenant-a", "openai#2"));
            Ok(expires)
        };
        let first_expiry = claims(grant.current()?)?;
        let elapsed = 2 * 86_400 + 1;
        clock.store(elapsed, Ordering::Relaxed);
        let now = first_expiry - LOOKUP_TTL_SECS + elapsed;
        assert!(first_expiry < now);
        assert!(claims(fork.current()?)? > now);

        let staged = ctx.stage_worker_grant()?;
        let competing = Lease::fixed(SecretString::new("other-turn"));
        let other_fork = competing.grant();
        // An in-flight upgrade cannot keep a cancelled lease usable.
        let _racing_reader = owner.0.clone();
        drop(owner);
        assert!(ctx.stage_worker_grant().is_err());
        assert!(fork.current().is_err());
        assert!(fork.for_fork().current().is_err());
        let child = staged
            .meter(async {
                assert!(other_fork.for_fork().current().is_err());
                let child = fork.for_fork();
                let token = child.current()?;
                let expiry = claims(token.clone())?;
                assert!((3660..3700).contains(&(expiry - now)));
                clock.fetch_add(3500, Ordering::Relaxed);
                assert_eq!(child.for_fork().current()?, token);
                Ok(child)
            })
            .await?;
        assert!(child.current().is_err());
        assert!(other_fork.current().is_ok());
        Ok(())
    }
}
