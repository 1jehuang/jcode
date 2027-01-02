//! GitHub credentials are local to a verified phone turn, not to its agent or
//! guest. The guest gets an opaque capability valid only for smart HTTP while
//! one Bash RPC and the original turn are both alive. No Git config files.
use super::*;
use serde::Deserialize;
use std::net::Ipv4Addr;
use std::sync::{OnceLock, Weak};
use tokio::sync::Semaphore;
use uuid::Uuid;

pub(super) mod delivery;
mod http;
#[cfg(test)]
mod tests;

pub(super) const PREFIX: &str = "/v1/sandbox/github/";
const TICKET: &str = "jcgit_";

#[derive(Clone)]
pub(super) struct Relay {
    commands: Arc<StdMutex<HashMap<Uuid, Arc<Command>>>>,
    uploads: Arc<Semaphore>,
    #[cfg(test)]
    upstream: Option<SocketAddr>,
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            commands: Default::default(),
            uploads: Arc::new(Semaphore::new(8)),
            #[cfg(test)]
            upstream: None,
        }
    }
}

/// The envelope isn't authority. Only a verified, prepared turn can bind it.
pub(super) struct Credentials {
    relay: Relay,
    token: SecretString,
    login: String,
    id: u64,
}

impl Credentials {
    pub(super) fn bind(self, workspace: &mut MobileWorkspace) -> Arc<Access> {
        Access::attach(workspace, OnceLock::from(Some(self)))
    }
}

pub(super) struct Access {
    // Only a live computer message may start with an unresolved phone receipt.
    // The first sandbox decision seals an unlinked turn, even if a phone is late.
    credentials: OnceLock<Option<Credentials>>,
    owner: MobileWorkspace,
}

impl Access {
    fn attach(
        workspace: &mut MobileWorkspace,
        credentials: OnceLock<Option<Credentials>>,
    ) -> Arc<Self> {
        let access = Arc::new(Self {
            credentials,
            owner: workspace.clone(),
        });
        workspace.github = Arc::downgrade(&access);
        access
    }

    fn credentials(&self) -> Option<&Credentials> {
        self.credentials.get_or_init(|| None).as_ref()
    }
}

/// Fixed at verified SSH connect, not derived from the command or any Git header.
#[derive(Clone)]
pub struct GitHubGuest {
    tenant: TenantId,
    session: String,
    address: Ipv4Addr,
}

struct Command {
    access: Weak<Access>,
    guest: GitHubGuest,
}

/// Never pin the registry entry across upload. A later registration, even with
/// the same ID, cannot satisfy this request's second check.
struct Admission {
    id: Uuid,
    command: Weak<Command>,
    source: Option<Ipv4Addr>,
}

impl Admission {
    fn access(&self, commands: &HashMap<Uuid, Arc<Command>>) -> Option<Arc<Access>> {
        let command = commands.get(&self.id)?;
        let same_command = self.command.ptr_eq(&Arc::downgrade(command));
        let access = command.access.upgrade()?;
        let guest = workspace_access::Guest {
            tenant: command.guest.tenant.as_key(),
            session: &command.guest.session,
            address: command.guest.address,
        };
        access
            .owner
            .git_authority()
            .permits_git(guest, self.source, same_command, now_unix_s())
            .then_some(access)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    github: Login<'a>,
    #[serde(borrow)]
    request: &'a serde_json::value::RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login<'a> {
    token: &'a str,
    login: &'a str,
    id: u64,
}

impl Relay {
    pub(super) fn open<'a>(&self, body: &'a [u8]) -> Option<(&'a [u8], Credentials)> {
        let Ok(envelope) = serde_json::from_slice::<Envelope>(body) else {
            // Reject the entire envelope without logging the private login.
            return None;
        };
        let Login { token, login, id } = envelope.github;
        // Existing phone Keychains can still hold a fine-grained PAT. Only a
        // user access token, never a refresh or installation token, may relay Git.
        let legacy = token.strip_prefix("github_pat_").is_some_and(|suffix| {
            (20..=244).contains(&suffix.len())
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
        // GitHub, not the claimed identity, authorizes each fetch or push.
        // Login and numeric ID only supply the default commit attribution.
        if !(legacy || github_oauth::access_token(token))
            || !valid_login(login)
            || !(1..=i64::MAX as u64).contains(&id)
        {
            return None;
        }
        let access = Credentials {
            relay: self.clone(),
            token: SecretString::new(token),
            login: login.into(),
            id,
        };
        Some((envelope.request.get().as_bytes(), access))
    }

    fn admit(&self, id: Uuid, source: Option<Ipv4Addr>) -> Option<Admission> {
        let Ok(commands) = self.commands.lock() else {
            oplog::log("Git access registry unavailable");
            return None;
        };
        let admission = Admission {
            id,
            command: Arc::downgrade(commands.get(&id)?),
            source,
        };
        admission.access(&commands)?;
        Some(admission)
    }
}

fn valid_login(login: &str) -> bool {
    (1..=39).contains(&login.len())
        && login.as_bytes()[0].is_ascii_alphanumeric()
        && login.as_bytes()[login.len() - 1].is_ascii_alphanumeric()
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl MobileWorkspace {
    pub fn github_enabled(&self) -> bool {
        self.git_authority().active(now_unix_s())
            && self.github.upgrade().is_some_and(|access| {
                self.same_turn(&access.owner) && access.credentials().is_some()
            })
    }

    /// Only the broker connector supplies this IPv4, after pin verification.
    /// A warm socket retains its original tenant and scoped session, not a turn.
    pub fn github_guest(&self, address: Ipv4Addr) -> GitHubGuest {
        GitHubGuest {
            tenant: self.tenant().clone(),
            session: self.session().into(),
            address,
        }
    }

    /// Called after selecting the private sandbox socket, never while making
    /// a model-visible tool call or addressing a reverse-attached computer.
    pub fn github_command(
        &self,
        guest: &GitHubGuest,
        command: &mut String,
    ) -> Option<GitHubCommand> {
        let access = self.github.upgrade()?;
        if !self.same_turn(&access.owner) {
            return None;
        }
        access.configure(guest, command, "https://runtime.jcode.sh")
    }
}

impl Access {
    fn configure(
        self: &Arc<Self>,
        guest: &GitHubGuest,
        command: &mut String,
        origin: &str,
    ) -> Option<GitHubCommand> {
        if !self.owner.git_authority().permits_guest(
            guest.tenant.as_key(),
            &guest.session,
            now_unix_s(),
        ) {
            return None;
        }
        let id = Uuid::new_v4();
        let credentials = self.credentials()?;
        let relay = credentials.relay.clone();
        {
            let Ok(mut commands) = relay.commands.lock() else {
                oplog::log("Cannot grant Git access: registry unavailable");
                return None;
            };
            let std::collections::hash_map::Entry::Vacant(slot) = commands.entry(id) else {
                return None;
            };
            slot.insert(Arc::new(Command {
                access: Arc::downgrade(self),
                guest: guest.clone(),
            }));
        }
        let guard = GitHubCommand { relay, id };
        let url = format!("{origin}{PREFIX}");
        // Neither the URL nor the stored remote contains credentials. Limit
        // the header to the relay path. The gateway's fixed body limit also
        // bounds http.postBuffer, so normal pushes use Content-Length.
        let settings = [
            (format!("url.{url}.insteadOf"), "https://github.com/".into()),
            (format!("url.{url}.insteadOf"), "git@github.com:".into()),
            (
                format!("url.{url}.insteadOf"),
                "ssh://git@github.com/".into(),
            ),
            (
                format!("http.{url}.extraHeader"),
                format!("Authorization: Bearer {TICKET}{}", id.simple()),
            ),
            (format!("http.{url}.followRedirects"), "false".into()),
            (format!("http.{url}.postBuffer"), MAX_BODY_BYTES.to_string()),
            (format!("credential.{url}.helper"), String::new()),
            ("user.name".into(), credentials.login.clone()),
            (
                "user.email".into(),
                format!(
                    "{}+{}@users.noreply.github.com",
                    credentials.id, credentials.login
                ),
            ),
        ];
        // Only fixed literals, decimal numbers, a UUID and the narrow login
        // alphabet above enter single quotes. Preserve the original script.
        let mut exports = format!(
            "export GIT_TERMINAL_PROMPT=0 GIT_CONFIG_COUNT={}",
            settings.len()
        );
        for (i, (key, value)) in settings.iter().enumerate() {
            exports.push_str(&format!(
                " GIT_CONFIG_KEY_{i}='{key}' GIT_CONFIG_VALUE_{i}='{value}'"
            ));
        }
        exports.push('\n');
        command.insert_str(0, &exports);
        Some(guard)
    }
}

/// Owned by the corresponding outstanding worker request. Not cloneable.
#[must_use]
pub struct GitHubCommand {
    relay: Relay,
    id: Uuid,
}

impl Drop for GitHubCommand {
    fn drop(&mut self) {
        self.relay
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}
