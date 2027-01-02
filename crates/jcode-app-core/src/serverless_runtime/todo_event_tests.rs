use super::*;
use crate::background::{BackgroundTaskManager, TaskResult};
use crate::tool::remote_exec::UnknownToolOutcome;
use crate::wait_registry;
use jcode_agent_runtime::{SoftInterruptMessage, SoftInterruptSource};

fn item(id: &str) -> TodoItem {
    TodoItem {
        id: format!("todo-{id}"),
        content: "Verify the device".into(),
        priority: "high".into(),
        status: "pending".into(),
        waiting_on: vec![id.into()],
        ..Default::default()
    }
}

#[tokio::test(start_paused = true)]
async fn only_fresh_actionable_links_arm_and_the_deadline_cannot_slide() {
    let open = [item("probe")];
    assert!(!committed(&[], &[], &open, &[])); // Non-hosted write.
    let watches = Arc::<Listeners>::default();
    CURRENT
        .scope(watches.clone(), async {
            assert!(!committed(&open, &[], &open, &[])); // Restored history.
            assert!(!armed());
            let impossible = [TodoGoal {
                cannot_complete: Some("no device".into()),
                ..Default::default()
            }];
            assert!(!committed(&[], &[], &open, &impossible));
            for status in ["completed", "cancelled"] {
                let mut closed = open.clone();
                closed[0].status = status.into();
                assert!(committed(&[], &[], &open, &[]));
                assert!(!committed(&open, &[], &closed, &[]));
                assert!(!armed());
            }
            let mut auth = open.clone();
            auth[0].requires_user_auth = Some(todo::TodoUserAuth {
                reason: "Sign in".into(),
            });
            assert!(!committed(&[], &[], &auth, &[]));
            assert!(committed(&auth, &[], &open, &[]));
            assert!(armed());
            for normal in [None, Some("STOP"), Some("completed"), Some("end_turn")] {
                assert!(can_wait_after(normal));
            }
            for stop in [
                "refusal",
                "content_filter",
                "max_tokens",
                "cancelled",
                "incomplete",
            ] {
                assert!(!can_wait_after(Some(stop)));
            }
            assert!(!committed(&open, &[], &[], &[]));
            assert!(!armed());
            watches.0.lock().unwrap().deadline = Some(Instant::now() + MAX_LISTEN);
            tokio::time::advance(MAX_LISTEN).await;
            assert!(!committed(&[], &[], &open, &[]));
            assert!(!armed());
        })
        .await;
}

#[tokio::test]
async fn early_results_coalesce_without_trusting_output_or_rearming() -> Result<()> {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let manager = BackgroundTaskManager::with_output_dir(home.root().join("tasks"));
    let sid = "listener::early";
    let done = manager
        .spawn("test", sid, |_| async {
            Ok(TaskResult::completed(Some(0)))
        })
        .await;
    let failed = manager
        .spawn("test", sid, |_| async { anyhow::bail!("untrusted error") })
        .await;
    let muted = manager
        .spawn("test", sid, |_| async { Ok(TaskResult::completed(None)) })
        .await;
    for task in [&done, &failed, &muted] {
        let result = manager
            .wait(&task.task_id, Duration::from_secs(5), false)
            .await
            .unwrap();
        assert_ne!(result.task.status, BackgroundTaskStatus::Running);
    }
    manager
        .update_delivery(&muted.task_id, false, false)
        .await?;
    let todos = [
        item(&done.task_id),
        item(&failed.task_id),
        item(&muted.task_id),
    ];
    todo::save_todos(sid, &todos)?;
    let watches = Arc::<Listeners>::default();
    let queue = SoftInterruptQueue::default();
    CURRENT
        .scope(watches.clone(), async {
            assert!(committed(&[], &[], &todos, &[]));
            let result = listen(&manager, &watches, sid, &queue).await?.unwrap();
            assert!(result.contains(&done.task_id) && result.contains("Completed"));
            assert!(result.contains(&failed.task_id) && result.contains("Failed"));
            assert!(!result.contains(&muted.task_id) && !result.contains("untrusted error"));
            assert_eq!(
                todo::load_todos(sid)?,
                todos,
                "termination is not proof of success"
            );
            assert!(!committed(&todos, &[], &[], &[]));
            assert!(!committed(&[], &[], &todos[..2], &[]));
            assert!(!armed());
            Ok(())
        })
        .await
}

#[tokio::test]
async fn unknown_or_foreign_receipt_gives_one_unverified_notice_without_details() -> Result<()> {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let manager = BackgroundTaskManager::with_output_dir(home.root().join("tasks"));
    let sid = "listener::owner";
    let task = manager
        .spawn("bash", sid, |_| async {
            Err(UnknownToolOutcome::new("private device detail").into())
        })
        .await;
    let result = manager
        .wait(&task.task_id, Duration::from_secs(5), false)
        .await
        .unwrap();
    assert!(result.task.outcome_unknown());
    let todos = [item(&task.task_id)];
    for session in [sid, "other::owner"] {
        todo::save_todos(session, &todos)?;
        let watches = Arc::<Listeners>::default();
        CURRENT
            .scope(watches.clone(), async {
                assert!(committed(&[], &[], &todos, &[]));
                let queue = SoftInterruptQueue::default();
                let notice = listen(&manager, &watches, session, &queue).await?.unwrap();
                assert!(notice.contains(&task.task_id) && notice.contains("outcome unknown"));
                assert!(notice.contains("Do not rerun automatically"));
                assert!(!notice.contains("private device detail") && !notice.contains("finished"));
                assert_eq!(todo::load_todos(session)?, todos);
                assert!(!armed());
                assert!(!committed(&[], &[], &todos, &[]));
                assert!(listen(&manager, &watches, session, &queue).await?.is_none());
                Ok::<_, anyhow::Error>(())
            })
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn user_input_preempts_the_listener_and_clearing_a_wait_disarms_it() -> Result<()> {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let manager = BackgroundTaskManager::with_output_dir(home.root().join("tasks"));
    let sid = "listener::input";
    let task = manager
        .spawn_with_notify("test", None, sid, true, true, |_| std::future::pending())
        .await;
    let todos = [item(&task.task_id)];
    todo::save_todos(sid, &todos)?;
    let watches = Arc::<Listeners>::default();
    let queue = SoftInterruptQueue::default();
    CURRENT
        .scope(watches.clone(), async {
            assert!(committed(&[], &[], &todos, &[]));
            for clear in [false, true] {
                let mut changes = wait_registry::subscribe_changes();
                let interrupt = async {
                    while wait_registry::current(sid).is_none() {
                        changes.changed().await.unwrap();
                    }
                    if clear {
                        todo::save_todos(sid, &[]).unwrap();
                    } else {
                        queue.lock().unwrap().push(SoftInterruptMessage {
                            content: "Check again".into(),
                            source: SoftInterruptSource::User,
                            images: vec![],
                            urgent: false,
                            client_id: None,
                        });
                        wait_registry::notify_user_input(sid);
                    }
                };
                let (notice, ()) = tokio::time::timeout(Duration::from_secs(2), async {
                    tokio::join!(listen(&manager, &watches, sid, &queue), interrupt)
                })
                .await?;
                assert!(notice?.is_none());
                assert_eq!(armed(), !clear);
                assert!(wait_registry::current(sid).is_none());
                assert_eq!(queue.lock().unwrap().len(), usize::from(!clear));
                queue.lock().unwrap().clear();
            }
            assert!(
                manager.cancel(&task.task_id).await?,
                "the listener must not cancel the command"
            );
            Ok(())
        })
        .await
}
