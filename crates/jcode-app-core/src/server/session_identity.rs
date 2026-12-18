use crate::protocol::{ServerEvent, SessionIdentity};
use std::path::Path;
use std::process::Command;

/// Build the attachment identity from the same session snapshot used for
/// History. Git is queried on the server host, never inferred on the client.
pub(super) fn session_identity_event(
    session_id: &str,
    working_dir: Option<String>,
    model: Option<String>,
) -> ServerEvent {
    let (git_root, git_branch) = working_dir
        .as_deref()
        .map(git_identity)
        .unwrap_or_default();
    ServerEvent::SessionIdentity {
        identity: SessionIdentity {
            session_id: session_id.to_string(),
            server_host: crate::agents_status::host_id().to_string(),
            working_dir,
            git_root,
            git_branch,
            model,
        },
    }
}

fn git_identity(working_dir: &str) -> (Option<String>, Option<String>) {
    let root = git_output(working_dir, &["rev-parse", "--show-toplevel"]);
    let branch = root.as_ref().and_then(|_| {
        git_output(working_dir, &["branch", "--show-current"]).filter(|branch| !branch.is_empty())
    });
    (root, branch)
}

fn git_output(working_dir: &str, args: &[&str]) -> Option<String> {
    if !Path::new(working_dir).is_dir() {
        return None;
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(working_dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(event: ServerEvent) -> SessionIdentity {
        match event {
            ServerEvent::SessionIdentity { identity } => identity,
            _ => panic!("expected session identity event"),
        }
    }

    #[test]
    fn live_and_persisted_history_use_the_same_session_identity_shape() {
        let live = identity(session_identity_event(
            "ses_live",
            Some("/definitely/not/a/git/repository".into()),
            Some("model-live".into()),
        ));
        let persisted = identity(session_identity_event(
            "ses_live",
            Some("/definitely/not/a/git/repository".into()),
            Some("model-live".into()),
        ));
        assert_eq!(live, persisted);
        assert_eq!(live.session_id, "ses_live");
        assert_eq!(live.model.as_deref(), Some("model-live"));
        assert!(!live.server_host.is_empty());
        assert_eq!(live.git_root, None);
        assert_eq!(live.git_branch, None);
    }

    #[test]
    fn missing_working_dir_is_explicit_and_does_not_probe_the_client_cwd() {
        let identity = identity(session_identity_event("ses_unknown", None, None));
        assert_eq!(identity.working_dir, None);
        assert_eq!(identity.git_root, None);
        assert_eq!(identity.git_branch, None);
        assert_eq!(identity.model, None);
    }

    #[test]
    fn git_root_and_branch_come_from_the_session_checkout() {
        let temp = tempfile::tempdir().expect("temporary checkout");
        let init = Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .args(["init", "--quiet", "--initial-branch=identity-test"])
            .status()
            .expect("run git init");
        assert!(init.success());
        let identity = identity(session_identity_event(
            "ses_git",
            Some(temp.path().display().to_string()),
            Some("model".into()),
        ));
        let expected_root = std::fs::canonicalize(temp.path()).unwrap();
        let actual_root = std::fs::canonicalize(identity.git_root.unwrap()).unwrap();
        assert_eq!(actual_root, expected_root);
        assert_eq!(identity.git_branch.as_deref(), Some("identity-test"));
    }
}
