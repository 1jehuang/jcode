//! Remote session identity guard.
//!
//! The server owns the truth about which host, checkout, and model a session
//! lives on. A client that silently reconnects to a different box (or a server
//! that got restarted in another repository) would otherwise keep typing into
//! the wrong session with no visible signal. This guard keeps the last
//! announced identity, announces a new attachment exactly once, and only warns
//! when a fact actually changed.
use crate::protocol::SessionIdentity;
use std::fmt;

/// What the client should do with a newly received identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::tui::app) enum IdentityUpdate {
    /// Nothing to show: identical facts, or a quiet reconnect.
    Quiet,
    /// First attachment (or a different session): announce it once.
    Announced(String),
    /// Same session, changed facts: warn about exactly what moved.
    Changed(String),
}

impl IdentityUpdate {
    pub(in crate::tui::app) fn message(&self) -> Option<&str> {
        match self {
            Self::Quiet => None,
            Self::Announced(message) | Self::Changed(message) => Some(message),
        }
    }
}

/// Last announced identity plus the session it belongs to.
#[derive(Default)]
pub(in crate::tui::app) struct IdentityGuard {
    current: Option<SessionIdentity>,
}

impl IdentityGuard {
    /// Forget the announced identity, e.g. when the user starts a new session
    /// or the connection is deliberately torn down.
    pub(in crate::tui::app) fn reset(&mut self) {
        self.current = None;
    }

    pub(in crate::tui::app) fn current(&self) -> Option<&SessionIdentity> {
        self.current.as_ref()
    }

    /// Fold a server identity event into the announced state.
    pub(in crate::tui::app) fn observe(&mut self, identity: SessionIdentity) -> IdentityUpdate {
        let previous = self.current.replace(identity.clone());
        let Some(previous) = previous else {
            return IdentityUpdate::Announced(format_announcement(&identity));
        };
        if previous == identity {
            return IdentityUpdate::Quiet;
        }
        if previous.session_id != identity.session_id {
            return IdentityUpdate::Announced(format_announcement(&identity));
        }
        IdentityUpdate::Changed(format_change(&previous, &identity))
    }
}

/// One-line attachment summary. Host and checkout are the facts that make a
/// mis-attachment dangerous, so they come first.
fn format_announcement(identity: &SessionIdentity) -> String {
    format!(
        "Attached to session {} on {}{}{}{}",
        identity.session_id,
        identity.server_host,
        Directory(identity.working_dir.as_deref()),
        Branch(identity.git_branch.as_deref()),
        Model(identity.model.as_deref()),
    )
}

/// Warn only about fields that differ, so an identical reconnect stays quiet.
fn format_change(previous: &SessionIdentity, current: &SessionIdentity) -> String {
    let mut changes = Vec::new();
    if previous.server_host != current.server_host {
        changes.push(format!(
            "host {} -> {}",
            previous.server_host, current.server_host
        ));
    }
    if previous.working_dir != current.working_dir {
        changes.push(format!(
            "working directory {} -> {}",
            Field(previous.working_dir.as_deref()),
            Field(current.working_dir.as_deref())
        ));
    }
    if previous.git_root != current.git_root {
        changes.push(format!(
            "git root {} -> {}",
            Field(previous.git_root.as_deref()),
            Field(current.git_root.as_deref())
        ));
    }
    if previous.git_branch != current.git_branch {
        changes.push(format!(
            "branch {} -> {}",
            Field(previous.git_branch.as_deref()),
            Field(current.git_branch.as_deref())
        ));
    }
    if previous.model != current.model {
        changes.push(format!(
            "model {} -> {}",
            Field(previous.model.as_deref()),
            Field(current.model.as_deref())
        ));
    }
    format!(
        "Session {} identity changed: {}. Verify you are attached to the intended server before editing.",
        current.session_id,
        changes.join("; ")
    )
}

struct Directory<'a>(Option<&'a str>);
impl fmt::Display for Directory<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(dir) => write!(f, " in {dir}"),
            None => Ok(()),
        }
    }
}

struct Branch<'a>(Option<&'a str>);
impl fmt::Display for Branch<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(branch) => write!(f, " (branch {branch})"),
            None => Ok(()),
        }
    }
}

struct Model<'a>(Option<&'a str>);
impl fmt::Display for Model<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(model) => write!(f, " using {model}"),
            None => Ok(()),
        }
    }
}

struct Field<'a>(Option<&'a str>);
impl fmt::Display for Field<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(value) => write!(f, "{value}"),
            None => write!(f, "(unknown)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(session: &str, host: &str, dir: &str, branch: &str) -> SessionIdentity {
        SessionIdentity {
            session_id: session.into(),
            server_host: host.into(),
            working_dir: Some(dir.into()),
            git_root: Some(dir.into()),
            git_branch: Some(branch.into()),
            model: Some("model-a".into()),
        }
    }

    #[test]
    fn first_attachment_announces_once_then_stays_quiet() {
        let mut guard = IdentityGuard::default();
        let update = guard.observe(identity("ses_1", "host-a", "/repo", "main"));
        let IdentityUpdate::Announced(message) = &update else {
            panic!("expected announcement, got {update:?}");
        };
        assert!(message.contains("host-a"));
        assert!(message.contains("/repo"));
        assert!(message.contains("branch main"));
        assert_eq!(
            guard.observe(identity("ses_1", "host-a", "/repo", "main")),
            IdentityUpdate::Quiet
        );
    }

    #[test]
    fn changed_host_warns_with_before_and_after() {
        let mut guard = IdentityGuard::default();
        guard.observe(identity("ses_1", "host-a", "/repo", "main"));
        let IdentityUpdate::Changed(message) =
            guard.observe(identity("ses_1", "host-b", "/repo", "main"))
        else {
            panic!("expected changed warning");
        };
        assert!(message.contains("host host-a -> host-b"));
        assert!(!message.contains("branch"), "unchanged fields must not warn: {message}");
    }

    #[test]
    fn changed_directory_branch_and_model_are_listed() {
        let mut guard = IdentityGuard::default();
        guard.observe(identity("ses_1", "host-a", "/repo", "main"));
        let mut next = identity("ses_1", "host-a", "/other", "lane-b");
        next.model = Some("model-b".into());
        let IdentityUpdate::Changed(message) = guard.observe(next) else {
            panic!("expected changed warning");
        };
        assert!(message.contains("working directory /repo -> /other"));
        assert!(message.contains("branch main -> lane-b"));
        assert!(message.contains("model model-a -> model-b"));
        assert!(!message.contains("host host-a"));
    }

    #[test]
    fn different_session_re_announces_instead_of_warning() {
        let mut guard = IdentityGuard::default();
        guard.observe(identity("ses_1", "host-a", "/repo", "main"));
        let update = guard.observe(identity("ses_2", "host-a", "/repo", "main"));
        assert!(matches!(update, IdentityUpdate::Announced(_)), "{update:?}");
    }

    #[test]
    fn reset_forgets_the_previous_attachment() {
        let mut guard = IdentityGuard::default();
        guard.observe(identity("ses_1", "host-a", "/repo", "main"));
        guard.reset();
        assert!(guard.current().is_none());
        assert!(matches!(
            guard.observe(identity("ses_1", "host-a", "/repo", "main")),
            IdentityUpdate::Announced(_)
        ));
    }
}
