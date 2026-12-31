//! GitHub credentials are local to a verified phone turn, not to its agent or
//! guest. The guest gets an opaque capability valid only for smart HTTP while
//! one Bash RPC and the original turn are both alive. No Git config files.
use super::*;
use serde::Deserialize;
use std::sync::Weak;
use tokio::sync::Semaphore;
use uuid::Uuid;

mod http;
#[cfg(test)]
mod tests;

pub(super) const PREFIX: &str = "/v1/sandbox/github/";
const TICKET: &str = "jcgit_";

#[derive(Clone)]
pub(super) struct Relay {
    commands: Arc<StdMutex<HashMap<Uuid, Weak<Access>>>>,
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

/// Only mobile_http::handle keeps a strong reference between tool calls.
/// An in-flight upstream request must not prolong any other request's access.
pub(super) struct Access {
    relay: Relay,
    token: SecretString,
    login: String,
    id: u64,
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
    pub(super) fn open<'a>(&self, body: &'a [u8]) -> Option<(&'a [u8], Arc<Access>)> {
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
        let access = Arc::new(Access {
            relay: self.clone(),
            token: SecretString::new(token),
            login: login.into(),
            id,
        });
        Some((envelope.request.get().as_bytes(), access))
    }

    fn lookup(&self, id: Uuid) -> Option<Arc<Access>> {
        let Ok(commands) = self.commands.lock() else {
            oplog::log("Git access registry unavailable");
            return None;
        };
        commands.get(&id)?.upgrade()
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
        self.git_authority().active(now_unix_s()) && self.github.strong_count() != 0
    }

    /// Called after selecting the private sandbox socket, never while making
    /// a model-visible tool call or addressing a reverse-attached computer.
    pub fn github_command(&self, command: &mut String) -> Option<GitHubCommand> {
        if !self.git_authority().active(now_unix_s()) {
            return None;
        }
        self.github
            .upgrade()?
            .configure(command, "https://runtime.jcode.sh")
    }
}

impl Access {
    fn configure(self: &Arc<Self>, command: &mut String, origin: &str) -> Option<GitHubCommand> {
        let id = Uuid::new_v4();
        let relay = self.relay.clone();
        {
            let Ok(mut commands) = relay.commands.lock() else {
                oplog::log("Cannot grant Git access: registry unavailable");
                return None;
            };
            commands.insert(id, Arc::downgrade(self));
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
            ("user.name".into(), self.login.clone()),
            (
                "user.email".into(),
                format!("{}+{}@users.noreply.github.com", self.id, self.login),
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
