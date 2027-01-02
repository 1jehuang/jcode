//! Display facts for the selected hosted session, never model input. The wire
//! format has no place for screen contents, account labels or command arguments.
use serde::{Deserialize, Serialize};

mod choice;
pub use choice::Choice;
mod store;
pub(super) use store::{index, load};

pub const MAX_ACTIONS: usize = 128;
pub(super) const MAX_BYTES: usize = 24 * 1024;

/// The same closed vocabulary as the dispatcher, including built-in aliases.
/// Do not accept an arbitrary string (not even one starting with a slash).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Command(&'static str);

impl Command {
    pub fn named(name: &str) -> Option<Self> {
        jcode_protocol::builtin_commands::REGISTERED_COMMANDS
            .iter()
            .find(|cmd| cmd.name == name)
            .map(|cmd| Self(cmd.name))
    }

    pub fn name(self) -> &'static str {
        self.0
    }
}

impl<'de> Deserialize<'de> for Command {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::named(&String::deserialize(deserializer)?)
            .ok_or_else(|| serde::de::Error::custom("unregistered command"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Setup(Choice),
    Command(Command),
    ModelSelected,
    Shell,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Setup(choice) => choice.label(),
            Self::Command(command) => command.name(),
            Self::ModelSelected => "Selected a model",
            Self::Shell => "! shell command",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub at_unix_s: u64,
    pub action: Action,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    #[default]
    Chat,
    Login,
    Import,
    Serverless,
    ModelPicker,
    StartChoice,
    Continue,
    Help,
    SessionPicker,
}

impl Surface {
    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Login => "sign-in",
            Self::Import => "import logins",
            Self::Serverless => "serverless sign-in",
            Self::ModelPicker => "model picker",
            Self::StartChoice => "start choice",
            Self::Continue => "continue session",
            Self::Help => "help",
            Self::SessionPicker => "session picker",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Header {
    Visible,
    ScrolledOff,
    #[default]
    Hidden,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub centered: bool,
    pub header: Header,
    pub surface: Surface,
}

/// One bounded, cumulative window per attachment. Coalescing frames, network
/// retries and a lost response cannot lose or duplicate a command in the window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub writer: u64,
    pub revision: u64,
    pub frame: Frame,
    pub header_seen: bool,
    pub skipped: u64,
    pub actions: Vec<Event>,
}

/// Only this projection reaches the admin viewer. Writer cursors stay private.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientView {
    pub updated_at_unix_s: u64,
    pub frame: Frame,
    pub header_seen: bool,
    pub truncated: bool,
    pub actions: Vec<Event>,
}

pub(super) async fn receive(
    stream: &mut super::TcpStream,
    store: &crate::TenantStore,
    session: &str,
    body: &[u8],
    metrics: &super::StdMutex<super::GatewayMetrics>,
) -> anyhow::Result<()> {
    use super::respond;
    // A burst of resizes must never take a user's turn allowance.
    let key = format!("view:{}", store.tenant_id().as_key());
    let allowed = metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .check_rate_limit(&key, 180);
    if !allowed {
        return respond(
            stream,
            "429 Too Many Requests",
            "text/plain",
            b"client view throttled",
        )
        .await;
    }
    let report = match serde_json::from_slice::<Report>(body) {
        Ok(r)
            if super::valid_session_id(session)
                && r.actions.len() <= MAX_ACTIONS
                && r.frame.cols != 0
                && r.frame.rows != 0 =>
        {
            r
        }
        _ => {
            return respond(
                stream,
                "400 Bad Request",
                "text/plain",
                b"invalid client view",
            )
            .await;
        }
    };
    let store = store.clone();
    let session = session.to_string();
    let result = tokio::task::spawn_blocking(move || {
        if store::record(&store, &session, report)? {
            super::onboarding::record_event(
                &store,
                "client_view",
                Some(&session),
                "Client display connected",
            );
        }
        Ok::<_, anyhow::Error>(())
    })
    .await;
    if matches!(result, Ok(Ok(()))) {
        respond(stream, "204 No Content", "text/plain", b"").await
    } else {
        respond(
            stream,
            "503 Service Unavailable",
            "text/plain",
            b"client view unavailable",
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_wire_rejects_arguments_custom_skills_and_unknown_fields() {
        for name in ["/login", "/model", "/help", "/?"] {
            let action = Action::Command(Command::named(name).unwrap());
            let json = serde_json::to_string(&action).unwrap();
            assert_eq!(serde_json::from_str::<Action>(&json).unwrap().label(), name);
        }
        for name in [
            "/login private",
            "/custom-skill",
            "/model\nprivate",
            "file.txt",
        ] {
            assert!(
                serde_json::from_value::<Action>(serde_json::json!({"command": name})).is_err()
            );
        }
        assert!(
            serde_json::from_str::<Event>(
                r#"{"at_unix_s":0,"action":"shell","args":"do not retain"}"#
            )
            .is_err()
        );
    }
}
