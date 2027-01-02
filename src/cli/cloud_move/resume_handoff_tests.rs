use super::*;

#[test]
fn cloud_resume_handoff_does_not_continue_or_grant_local_resources() {
    let command = handoff_command(crate::tui::CloudHandoff::RemoteResume {
        session_id: "session_cloud_123".into(),
        host: "dev-cloud".into(),
        working_dir: Some("/workspace/project".into()),
    })
    .unwrap();
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(args.windows(2).any(|pair| pair == ["--ssh", "dev-cloud"]));
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--resume", "session_cloud_123"])
    );
    for name in [
        "JCODE_CLOUD_CONTINUE_MESSAGE",
        "JCODE_CLOUD_ENV_SESSION",
        "JCODE_SOCKET",
    ] {
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == name && value.is_none())
        );
    }
}

#[test]
fn cloud_migration_handoff_still_continues_the_moved_task() {
    let command = handoff_command(crate::tui::CloudHandoff::Remote {
        session_id: "session_cloud_123".into(),
        host: "dev-cloud".into(),
        working_dir: None,
    })
    .unwrap();
    assert!(
        command
            .get_envs()
            .any(|(key, value)| key == "JCODE_CLOUD_CONTINUE_MESSAGE" && value.is_some())
    );
}
