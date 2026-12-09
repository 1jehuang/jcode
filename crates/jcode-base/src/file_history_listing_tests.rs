use super::*;

#[test]
fn checkpoint_listing_observes_each_path_once_and_refreshes_next_time() {
    let _env = crate::storage::lock_test_env();
    let (_home, work) = fixture();
    let first = work.path().join("first");
    let second = work.path().join("second");
    fs::write(&first, b"original first").unwrap();
    fs::write(&second, b"original second").unwrap();
    let mut session = crate::session::Session::create(None, None);
    for index in 0..12 {
        user(&mut session, &format!("input {index}"));
        mutate(
            &session.id,
            &first,
            Some(format!("first {index}").as_bytes()),
        )
        .unwrap();
        mutate(
            &session.id,
            &second,
            Some(format!("second {index}").as_bytes()),
        )
        .unwrap();
    }
    for unavailable in [false, true] {
        if unavailable {
            fs::remove_file(&first).unwrap();
            fs::create_dir(&first).unwrap();
        }
        conversation::OBSERVED_PATHS.with(|count| count.set(0));
        let listed = session.rewind_checkpoints().unwrap();
        assert_eq!(listed.len(), 12);
        assert!(
            listed
                .iter()
                .all(|checkpoint| checkpoint.changed_file_count == 2)
        );
        assert!(
            listed
                .iter()
                .all(|checkpoint| checkpoint.can_restore_files == !unavailable)
        );
        assert_eq!(
            conversation::OBSERVED_PATHS.with(std::cell::Cell::get),
            2,
            "each distinct path must be observed only once per transcript listing"
        );
        conversation::OBSERVED_PATHS.with(|count| count.set(0));
        let legacy = checkpoints(&session.id).unwrap();
        assert!(
            legacy
                .iter()
                .all(|checkpoint| checkpoint.can_restore_files == !unavailable)
        );
        assert_eq!(
            conversation::OBSERVED_PATHS.with(std::cell::Cell::get),
            2,
            "legacy reports need the same per-listing observation sharing"
        );
    }
}

#[test]
fn unavailable_history_keeps_transcript_only_targets_and_durable_rewind() {
    let _env = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for unreadable in [false, true] {
                let (_home, work) = fixture();
                let path = work.path().join("file");
                fs::write(&path, b"before").unwrap();
                let mut session = crate::session::Session::create(None, None);
                user(&mut session, "first");
                let text = |value: &str| ContentBlock::Text {
                    text: value.into(),
                    cache_control: None,
                };
                session.add_message(Role::Assistant, vec![text("first reply")]);
                mutate(&session.id, &path, Some(b"after")).unwrap();
                let sidecar = directory(&session.id).unwrap().join("history.json");
                if unreadable {
                    fs::remove_file(&sidecar).unwrap();
                    fs::create_dir(&sidecar).unwrap();
                } else {
                    fs::write(&sidecar, b"{damaged history").unwrap();
                }
                assert!(session.create_rewind_checkpoint("second").is_err());
                let input_id = session.add_message(
                    Role::User,
                    vec![
                        text("second"),
                        ContentBlock::Image {
                            media_type: "image/png".into(),
                            data: "aHVtYW4=".into(),
                        },
                    ],
                );
                session.add_message(Role::Assistant, vec![text("second reply")]);
                session.save().unwrap();
                let before_ids: Vec<_> = session
                    .messages
                    .iter()
                    .map(|message| message.id.clone())
                    .collect();
                let targets = session.rewind_checkpoints().unwrap();
                let id = format!("message:{input_id}");
                assert!(
                    targets
                        .iter()
                        .any(|target| target.id == id && target.prompt == "second")
                );
                assert!(
                    targets
                        .iter()
                        .all(|target| !target.can_restore_files && target.changed_file_count == 0)
                );
                for mode in [RewindMode::FilesOnly, RewindMode::ConversationAndFiles] {
                    assert!(session.rewind_checkpoint(&id, mode).await.is_err());
                    assert_eq!(
                        session
                            .messages
                            .iter()
                            .map(|message| &message.id)
                            .collect::<Vec<_>>(),
                        before_ids.iter().collect::<Vec<_>>()
                    );
                    assert_eq!(fs::read(&path).unwrap(), b"after");
                }
                let restored = session
                    .rewind_checkpoint(&id, RewindMode::ConversationOnly)
                    .await
                    .unwrap();
                assert_eq!(restored.prompt, "second");
                assert_eq!(
                    restored.images,
                    vec![("image/png".into(), "aHVtYW4=".into())]
                );
                assert_eq!(restored.restored_files, 0);
                assert_eq!(session.messages.len(), 2);
                let saved = crate::session::Session::load(&session.id).unwrap();
                assert_eq!(
                    saved
                        .messages
                        .iter()
                        .map(|message| &message.id)
                        .collect::<Vec<_>>(),
                    session
                        .messages
                        .iter()
                        .map(|message| &message.id)
                        .collect::<Vec<_>>()
                );
                assert_eq!(fs::read(&path).unwrap(), b"after");
                if unreadable {
                    assert!(sidecar.is_dir());
                } else {
                    assert_eq!(fs::read(&sidecar).unwrap(), b"{damaged history");
                }
                assert!(
                    session
                        .rewind_checkpoint(&id, RewindMode::ConversationOnly)
                        .await
                        .is_err()
                );
            }
        });
}

#[test]
fn unfinished_file_restore_errors_still_block_transcript_rewind() {
    let _env = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for missing_backup in [false, true] {
                let (_home, work) = fixture();
                let path = fs::canonicalize(work.path()).unwrap().join("file");
                fs::write(&path, b"before").unwrap();
                let mut session = crate::session::Session::create(None, None);
                user(&mut session, "first");
                mutate(&session.id, &path, Some(b"after")).unwrap();
                let dir = directory(&session.id).unwrap();
                let mut history = load(&dir).unwrap();
                let change = Change {
                    path: path.clone(),
                    before: history.expected[&path].clone(),
                    after: history.checkpoints[0].before[&path].clone(),
                };
                history.restoring = vec![change.clone()];
                save(&dir, &history).unwrap();
                apply(&dir, &change, false).unwrap();
                if missing_backup {
                    let backup = dir.join("blobs").join(change.before.blob.as_ref().unwrap());
                    assert!(backup.is_file());
                    fs::remove_file(backup).unwrap();
                } else {
                    fs::write(&path, b"external change").unwrap();
                }
                let original_file = fs::read(&path).unwrap();
                let original_sidecar = fs::read(dir.join("history.json")).unwrap();
                let original_ids: Vec<_> = session
                    .messages
                    .iter()
                    .map(|message| message.id.clone())
                    .collect();
                assert!(session.rewind_checkpoints().is_err());
                let id = format!("message:{}", original_ids[0]);
                assert!(
                    session
                        .rewind_checkpoint(&id, RewindMode::ConversationOnly)
                        .await
                        .is_err()
                );
                let saved = crate::session::Session::load(&session.id).unwrap();
                assert_eq!(
                    session
                        .messages
                        .iter()
                        .map(|message| &message.id)
                        .collect::<Vec<_>>(),
                    original_ids.iter().collect::<Vec<_>>()
                );
                assert_eq!(
                    saved
                        .messages
                        .iter()
                        .map(|message| &message.id)
                        .collect::<Vec<_>>(),
                    original_ids.iter().collect::<Vec<_>>()
                );
                assert_eq!(fs::read(&path).unwrap(), original_file);
                assert_eq!(
                    fs::read(dir.join("history.json")).unwrap(),
                    original_sidecar
                );
            }
        });
}
