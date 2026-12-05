use super::*;

fn status(id: &str, owner: &str) -> serde_json::Value {
    serde_json::json!({"task_id":id,"tool_name":"bash","session_id":owner,"status":"completed",
        "exit_code":0,"error":null,"started_at":"2026-01-01T00:00:00Z","completed_at":null,"duration_secs":12.0})
}

fn row(id: &str) -> crate::tui::BackgroundTaskRow {
    crate::tui::BackgroundTaskRow {
        task_id: id.into(),
        label: "command".into(),
        percent: None,
        status: crate::tui::BackgroundTaskRowStatus::Running,
        completed_at: None,
    }
}

#[test]
fn tasks_dialog_status_requires_matching_owner_and_valid_bounded_metadata() {
    let home = tempfile::tempdir().unwrap();
    let manager =
        crate::background::BackgroundTaskManager::with_output_dir(home.path().to_path_buf());
    let item = row("read-task");
    let path = manager.status_path_for(&item.task_id);
    std::fs::write(manager.output_path_for(&item.task_id), "owned output").unwrap();
    for value in [
        status("other-id", "owner"),
        status("read-task", "other-owner"),
    ] {
        std::fs::write(&path, value.to_string()).unwrap();
        let snapshot = shell_snapshot(&item, "owner", Some(&manager));
        assert!(snapshot.output.is_none());
        assert_eq!(
            snapshot.status,
            crate::tui::BackgroundTaskRowStatus::Running
        );
    }
    std::fs::write(&path, status("read-task", "owner").to_string()).unwrap();
    let snapshot = shell_snapshot(&item, "owner", Some(&manager));
    assert_eq!(snapshot.output.unwrap(), ["owned output"]);
    assert_eq!(snapshot.runtime_secs, Some(12));
    assert_eq!(snapshot.exit_code, Some(0));
    assert_eq!(
        snapshot.status,
        crate::tui::BackgroundTaskRowStatus::Completed
    );
    for bytes in [
        "{broken".into(),
        format!("{}{}", " ".repeat(64 * 1024), status("read-task", "owner")),
    ] {
        std::fs::write(&path, bytes).unwrap();
        assert!(
            shell_snapshot(&item, "owner", Some(&manager))
                .output
                .is_none()
        );
    }
    assert!(!plain_task_id("../read-task"));
    assert!(!plain_task_id("/read-task"));
    assert!(!plain_task_id("."));
    assert!(
        shell_snapshot(&row("../read-task"), "owner", Some(&manager))
            .output
            .is_none()
    );
}

#[test]
fn tasks_dialog_terminal_row_never_regresses_from_old_status_file() {
    let home = tempfile::tempdir().unwrap();
    let manager =
        crate::background::BackgroundTaskManager::with_output_dir(home.path().to_path_buf());
    let mut item = row("old-status");
    item.status = crate::tui::BackgroundTaskRowStatus::Failed;
    let mut value = status(&item.task_id, "owner");
    value["status"] = "running".into();
    std::fs::write(manager.status_path_for(&item.task_id), value.to_string()).unwrap();
    assert_eq!(
        shell_snapshot(&item, "owner", Some(&manager)).status,
        crate::tui::BackgroundTaskRowStatus::Failed
    );
}

#[test]
fn tasks_dialog_ssh_never_reads_matching_laptop_task_files() {
    if super::super::commands_dispatch::ssh_test_runs_in_child(
        "tasks_dialog_ssh_never_reads_matching_laptop_task_files",
    ) {
        return;
    }
    crate::env::set_var("JCODE_GLOBAL_HOME", std::env::var("JCODE_HOME").unwrap());
    let _render_lock = crate::tui::ui::render_state_test_lock();
    let mut app = crate::tui::app::tests::create_test_app();
    app.is_remote = true;
    app.set_remote_prompt_history_session("remote-owner");
    let manager = crate::background::global();
    let id = "ssh-matching-task";
    std::fs::write(
        manager.status_path_for(id),
        status(id, "remote-owner").to_string(),
    )
    .unwrap();
    std::fs::write(manager.output_path_for(id), "LAPTOP_PRIVATE_OUTPUT").unwrap();
    app.upsert_running_background_task(id.into(), "remote command".into(), None);
    app.open_tasks_dialog();
    app.handle_key(KeyCode::Enter, KeyModifiers::NONE).unwrap();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 25)).unwrap();
    terminal
        .draw(|frame| app.dialog.as_ref().unwrap().render(frame, frame.area()))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(
        text.contains("Output not available from this client"),
        "{text}"
    );
    assert!(!text.contains("LAPTOP_PRIVATE_OUTPUT"));
    assert!(
        !text.contains("done"),
        "SSH state must not come from local status"
    );
    std::fs::remove_file(manager.status_path_for(id)).unwrap();
    std::fs::remove_file(manager.output_path_for(id)).unwrap();
}

#[test]
fn tasks_dialog_local_cancel_is_owned_and_does_not_block_the_input_thread() {
    if super::super::commands_dispatch::ssh_test_runs_in_child(
        "tasks_dialog_local_cancel_is_owned_and_does_not_block_the_input_thread",
    ) {
        return;
    }
    crate::env::remove_var("JCODE_SSH_REMOTE");
    let home = std::env::var("JCODE_HOME").unwrap();
    crate::env::set_var("JCODE_GLOBAL_HOME", &home);
    let tmp = std::path::Path::new(&home).join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    crate::env::set_var("TMPDIR", &tmp);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    for owned in [false, true] {
        let mut app = crate::tui::app::tests::create_test_app();
        rt.block_on(async {
            let manager = crate::background::global();
            let owner = if owned {
                app.session.id.as_str()
            } else {
                "another-session"
            };
            let info = manager
                .spawn("bash", owner, |_| std::future::pending())
                .await;
            app.upsert_running_background_task(
                info.task_id.clone(),
                "pending synthetic task".into(),
                None,
            );
            app.open_tasks_dialog();
            app.handle_key(KeyCode::Char('x'), KeyModifiers::NONE)
                .unwrap();
            assert!(app.tasks_ui.local_stop.is_some());
            tokio::time::timeout(Duration::from_secs(2), async {
                while app.tasks_ui.local_stop.is_some() {
                    app.refresh_tasks_dialog();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            if owned {
                assert!(!manager.is_live_task(&info.task_id));
            } else {
                assert!(manager.is_live_task(&info.task_id));
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 20)).unwrap();
                terminal
                    .draw(|frame| app.dialog.as_ref().unwrap().render(frame, frame.area()))
                    .unwrap();
                let text: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(text.contains("does not belong to this session"), "{text}");
                assert!(manager.cancel(&info.task_id).await.unwrap());
            }
        });
    }
}

#[cfg(unix)]
#[test]
fn tasks_dialog_artifact_pipes_never_block_the_ui_reader() {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    };
    for kind in ["status", "output"] {
        let home = tempfile::tempdir().unwrap();
        let manager = std::sync::Arc::new(
            crate::background::BackgroundTaskManager::with_output_dir(home.path().to_path_buf()),
        );
        let id = "pipe-task";
        let pipe = if kind == "status" {
            manager.status_path_for(id)
        } else {
            std::fs::write(manager.status_path_for(id), status(id, "owner").to_string()).unwrap();
            manager.output_path_for(id)
        };
        let name = CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: the owned temporary path is NUL-terminated and mode is private.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            tx.send(shell_snapshot(&row(id), "owner", Some(&manager)).output)
                .unwrap();
        });
        let result = rx.recv_timeout(Duration::from_secs(2));
        if result.is_err() {
            // Release the old blocking reader so the failing regression leaves no thread behind.
            let writer = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&pipe)
                .unwrap();
            drop(writer);
        }
        reader.join().unwrap();
        assert!(
            matches!(result, Ok(None)),
            "{kind} pipe blocked the task UI reader: {result:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn tasks_dialog_artifact_links_do_not_read_another_file() {
    for kind in ["status", "output"] {
        let home = tempfile::tempdir().unwrap();
        let manager =
            crate::background::BackgroundTaskManager::with_output_dir(home.path().join("tasks"));
        let id = "linked-task";
        let target = home.path().join("outside");
        if kind == "status" {
            std::fs::write(&target, status(id, "owner").to_string()).unwrap();
            std::os::unix::fs::symlink(&target, manager.status_path_for(id)).unwrap();
            std::fs::write(manager.output_path_for(id), "outside artifact sentinel").unwrap();
        } else {
            std::fs::write(manager.status_path_for(id), status(id, "owner").to_string()).unwrap();
            std::fs::write(&target, "outside artifact sentinel").unwrap();
            std::os::unix::fs::symlink(&target, manager.output_path_for(id)).unwrap();
        }
        assert!(
            shell_snapshot(&row(id), "owner", Some(&manager))
                .output
                .is_none(),
            "{kind}"
        );
    }
}
