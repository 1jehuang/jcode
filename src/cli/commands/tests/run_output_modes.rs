use super::*;

#[tokio::test]
async fn run_video_attaches_once_in_all_output_modes() {
    let _guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&[
        "JCODE_HOME",
        "JCODE_RUN_AUTO_POKE",
        "JCODE_RUN_AUTO_POKE_MAX_TURNS",
    ]);
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    crate::env::set_var("JCODE_RUN_AUTO_POKE", "1");
    crate::env::set_var("JCODE_RUN_AUTO_POKE_MAX_TURNS", "2");
    let video = home.path().join("demo.mp4");
    assert!(RunPrompt::load("watch", std::slice::from_ref(&video)).is_err());
    std::fs::write(&video, b"\0\0\0\x18ftypisom\0\0\0\0isommp42").unwrap();

    for mode in ["plain", "json", "ndjson"] {
        let provider: Arc<dyn Provider> = Arc::new(TestProvider);
        let registry = Registry::new(provider.clone()).await;
        let mut agent = crate::agent::Agent::new(provider.clone(), registry);
        crate::todo::save_todos(
            agent.session_id(),
            &[test_todo("open", "pending", "high", None, None)],
        )
        .unwrap();
        run_single_message_with_agent(
            &mut agent,
            provider,
            RunPrompt::load("watch", std::slice::from_ref(&video)).unwrap(),
            mode == "json",
            mode == "ndjson",
        )
        .await
        .unwrap();

        let session = crate::session::Session::load(agent.session_id()).unwrap();
        let mut videos = Vec::new();
        let mut followed_up = false;
        for message in &session.messages {
            for block in &message.content {
                match block {
                    crate::message::ContentBlock::Video { media_type, data } => {
                        videos.push((media_type.as_str(), data.as_str()));
                        assert!(message.content.iter().any(|block| matches!(block,
                            crate::message::ContentBlock::Text { text, .. } if text.contains("watch")
                        )), "{mode} attached video to the wrong turn");
                    }
                    crate::message::ContentBlock::Text { text, .. } => {
                        followed_up |= crate::todo::is_auto_poke_message(text);
                    }
                    _ => {}
                }
            }
        }
        assert!(followed_up, "{mode} must exercise a follow-up turn");
        assert_eq!(
            videos,
            [("video/mp4", "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy")],
            "{mode}"
        );
    }
}

#[tokio::test]
async fn run_dependency_resumes_same_session_in_all_output_modes() {
    let _guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&[
        "JCODE_HOME",
        "JCODE_RUN_AUTO_POKE",
        "JCODE_RUN_AUTO_POKE_MAX_TURNS",
    ]);
    let temp = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::set_var("JCODE_RUN_AUTO_POKE", "1");
    crate::env::set_var("JCODE_RUN_AUTO_POKE_MAX_TURNS", "2");
    for (mode, json, ndjson) in [
        ("plain", false, false),
        ("capture", true, false),
        ("ndjson", false, true),
    ] {
        let provider: Arc<dyn Provider> = Arc::new(TestProvider);
        let registry = Registry::new(provider.clone()).await;
        let mut agent = crate::agent::Agent::new(provider.clone(), registry);
        let session_id = agent.session_id().to_string();
        let (finish, wait) = tokio::sync::oneshot::channel();
        let task = crate::background::global()
            .spawn_with_notify("test", None, &session_id, true, true, |path| async move {
                let _ = wait.await;
                tokio::fs::write(path, "CLI completion output sentinel").await?;
                Ok(crate::background::TaskResult::completed(Some(0)))
            })
            .await;
        crate::todo::save_todos(&session_id, &[dependency_todo("waiting", &[&task.task_id])])
            .unwrap();
        {
            let mut run = std::pin::pin!(run_single_message_with_agent(
                &mut agent,
                provider,
                "go".into(),
                json,
                ndjson
            ));
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    tokio::select! {
                        result = &mut run => panic!("{mode} finished before dependency completion: {result:?}"),
                        _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
                    }
                    if !crate::background::global()
                        .status(&task.task_id)
                        .await
                        .unwrap()
                        .wake
                    {
                        break;
                    }
                }
            })
            .await
            .expect("CLI must take continuation ownership while dependency is running");
            finish.send(()).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut run)
                .await
                .unwrap()
                .unwrap();
        }
        let session = crate::session::Session::load(&session_id).unwrap();
        let inputs: Vec<_> = session
            .messages
            .iter()
            .filter(|message| message.role == crate::message::Role::User)
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                crate::message::ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        // Session/runtime context may also be persisted as user-role content.
        // Count our continuations, not those unrelated injected reminders.
        let completions: Vec<_> = inputs
            .iter()
            .filter(|text| text.contains("[auto] Background dependency"))
            .collect();
        assert_eq!(completions.len(), 1, "{mode} must resume exactly once");
        assert!(
            completions[0].contains("CLI completion output sentinel"),
            "{mode}"
        );
        assert!(
            !inputs
                .iter()
                .any(|text| crate::todo::is_auto_poke_message(text)),
            "{mode} must not spend an incomplete retry or completion gate on the wait"
        );
    }
}
