use super::*;

fn user_texts(session: &crate::session::Session) -> impl Iterator<Item = &str> {
    session
        .messages
        .iter()
        .filter(|message| message.role == crate::message::Role::User)
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            crate::message::ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
}

#[tokio::test]
async fn run_legacy_related_directions_do_not_add_turns_in_all_output_modes() {
    let _guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&[
        "JCODE_HOME",
        "JCODE_RUN_AUTO_POKE",
        "JCODE_RUN_AUTO_POKE_MAX_TURNS",
    ]);
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    let todos = [test_todo(
        "ship",
        "completed",
        "high",
        Some(ConfidenceState::Validated),
        Some(ConfidenceState::Validated),
    )];
    let plan = crate::todo::TodoPlan {
        future_work: vec![crate::todo::FutureDirection {
            name: "Verify the shipped result".into(),
            relevance: crate::todo::IntentRelevance::Related,
            promoted_in: None,
        }],
        ..Default::default()
    };
    let pending = [test_todo("ship", "pending", "high", None, None)];
    let incomplete = crate::todo::build_auto_poke_message(1);
    let undelivered = [run_delivery_goal("ship")];
    let delivery = crate::todo::undelivered_goal_message(&todos, &undelivered).unwrap();
    let blocked = [crate::todo::TodoGoal {
        cannot_complete: Some("Required source no longer exists".into()),
        ..Default::default()
    }];

    // A legacy unpromoted direction must not buy a turn. Real open work and
    // undelivered goals still get their usual continuations.
    for (enabled, max_turns, todos, goals, expected) in [
        ("1", "4", &todos, &[][..], None),
        ("0", "4", &todos, &[][..], None),
        ("1", "1", &todos, &[][..], None),
        ("1", "4", &todos, &undelivered[..], Some(delivery.as_str())),
        ("1", "4", &todos, &blocked[..], None),
        ("1", "2", &pending, &[][..], Some(incomplete.as_str())),
    ] {
        crate::env::set_var("JCODE_RUN_AUTO_POKE", enabled);
        crate::env::set_var("JCODE_RUN_AUTO_POKE_MAX_TURNS", max_turns);
        for mode in ["plain", "capture", "ndjson"] {
            let provider: Arc<dyn Provider> = Arc::new(TestProvider);
            let registry = Registry::new(provider.clone()).await;
            let mut agent = crate::agent::Agent::new(provider.clone(), registry);
            crate::todo::save_todos(agent.session_id(), todos).unwrap();
            crate::todo::save_plan(agent.session_id(), &plan).unwrap();
            crate::todo::save_goals(agent.session_id(), goals).unwrap();
            run_single_message_with_agent(
                &mut agent,
                provider,
                "go".into(),
                mode == "capture",
                mode == "ndjson",
            )
            .await
            .unwrap();

            let session = crate::session::Session::load(agent.session_id()).unwrap();
            // Count TestProvider replies even if a retired prompt is no longer
            // recognized by the auto-poke classifier.
            let turns = session
                .messages
                .iter()
                .filter(|message| message.role == crate::message::Role::Assistant)
                .count();
            assert_eq!(
                turns,
                1 + expected.as_slice().len(),
                "{mode}, enabled={enabled}, max_turns={max_turns}, goals={goals:?}"
            );
            let pokes: Vec<_> = user_texts(&session)
                .filter(|text| crate::todo::is_auto_poke_message(text))
                .collect();
            assert_eq!(
                pokes,
                expected.as_slice(),
                "{mode}, enabled={enabled}, max_turns={max_turns}, goals={goals:?}"
            );
        }
    }
}

#[tokio::test]
async fn unreadable_goals_keep_poking_open_todos_in_all_output_modes() {
    use crate::todo::store::{TodoFile, todo_file_path};
    let _guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&[
        "JCODE_HOME",
        "JCODE_RUN_AUTO_POKE",
        "JCODE_RUN_AUTO_POKE_MAX_TURNS",
    ]);
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    crate::env::set_var("JCODE_RUN_AUTO_POKE", "1");
    crate::env::set_var("JCODE_RUN_AUTO_POKE_MAX_TURNS", "6");
    for mode in ["plain", "capture", "ndjson"] {
        let provider: Arc<dyn Provider> = Arc::new(TestProvider);
        let mut agent = crate::agent::Agent::new(provider.clone(), Registry::empty());
        let todos = [test_todo("deploy", "pending", "high", None, None)];
        crate::todo::save_todos(agent.session_id(), &todos).unwrap();
        let goals = todo_file_path(home.path(), agent.session_id(), TodoFile::Goals);
        std::fs::write(goals, "not json").unwrap();
        run_single_message_with_agent(
            &mut agent,
            provider,
            "go".into(),
            mode == "capture",
            mode == "ndjson",
        )
        .await
        .unwrap();
        let session = crate::session::Session::load(agent.session_id()).unwrap();
        assert_eq!(
            user_texts(&session)
                .filter(|text| crate::todo::is_auto_poke_message(text))
                .count(),
            2,
            "{mode}"
        );
    }
}

#[tokio::test]
async fn two_tool_free_pokes_stop_in_all_output_modes() {
    let _guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&[
        "JCODE_HOME",
        "JCODE_RUN_AUTO_POKE",
        "JCODE_RUN_AUTO_POKE_MAX_TURNS",
    ]);
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    crate::env::set_var("JCODE_RUN_AUTO_POKE", "1");
    // Bound a regression without letting the ordinary turn limit mask it.
    crate::env::set_var("JCODE_RUN_AUTO_POKE_MAX_TURNS", "6");
    for mode in ["plain", "capture", "ndjson"] {
        let provider: Arc<dyn Provider> = Arc::new(TestProvider);
        let mut agent = crate::agent::Agent::new(provider.clone(), Registry::empty());
        let todos = [test_todo("deploy", "pending", "high", None, None)];
        crate::todo::save_todos(agent.session_id(), &todos).unwrap();
        run_single_message_with_agent(
            &mut agent,
            provider,
            "go".into(),
            mode == "capture",
            mode == "ndjson",
        )
        .await
        .unwrap();
        let session = crate::session::Session::load(agent.session_id()).unwrap();
        assert_eq!(
            user_texts(&session)
                .filter(|text| crate::todo::is_auto_poke_message(text))
                .count(),
            2,
            "{mode}"
        );
        assert_eq!(crate::todo::load_todos(agent.session_id()).unwrap(), todos);
    }
}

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
        let inputs: Vec<_> = user_texts(&session).collect();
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
