use super::*;
use jcode_env::EnvVarGuard;

fn text(value: &str) -> ContentBlock {
    ContentBlock::Text {
        text: value.to_owned(),
        cache_control: None,
    }
}

fn checkpoint(path: &Path, prepared: &Prepared) -> SessionProgress {
    SessionProgress {
        wire_version: WIRE_VERSION,
        revision: Some(session_revision(path)),
        uploaded: prepared.uploaded,
        fingerprint: Some(prepared.fingerprint),
        mtime_ms: session_mtime_ms(path),
        turn_notice: None,
    }
}

fn seed(mebibytes: usize) -> (Session, PathBuf, SessionProgress, Cursor) {
    let mut session = Session::create_with_id("append-sync".into(), None, Some("fixture".into()));
    session.is_debug = false;
    session.add_message(Role::User, vec![text("initial")]);
    session.add_message(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: "fixture-call".into(),
            content: "x".repeat(mebibytes * 1024 * 1024),
            is_error: None,
        }],
    );
    session.save().unwrap();
    let path = crate::session::session_path(&session.id).unwrap();
    let prepared = prepare(
        &path,
        &session.id,
        session_revision(&path),
        &SessionProgress::default(),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(prepared.uploaded, 2);
    let progress = checkpoint(&path, &prepared);
    (session, path, progress, prepared.cursor.unwrap())
}

#[test]
fn large_acknowledged_history_reads_only_the_appended_journal() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let mut session = Session::create_with_id("large-sync".into(), None, Some("fixture".into()));
    session.is_debug = false;
    session.add_message(Role::User, vec![text("initial")]);
    let mut hidden = session.messages[0].clone();
    hidden.content = vec![text("<system-reminder>hidden")].into();
    for i in 0..65_536 {
        hidden.id = format!("hidden-{i}");
        session.messages.push(hidden.clone());
    }
    session.save().unwrap();
    let path = crate::session::session_path(&session.id).unwrap();
    let load = |ack: &SessionProgress, cursor| {
        prepare(&path, "large-sync", session_revision(&path), ack, cursor)
            .unwrap()
            .unwrap()
    };
    let initial = load(&SessionProgress::default(), None);
    let progress = checkpoint(&path, &initial);
    assert_eq!(progress.uploaded, 65_537);
    let loads = SNAPSHOT_LOADS.get();
    session.add_message(Role::Assistant, vec![text("new reply")]);
    session.save().unwrap();
    let next = load(&progress, initial.cursor);
    assert_eq!(next.messages, wire_messages(&session, progress.uploaded));
    assert_eq!(
        next.fingerprint,
        wire_fingerprint(&wire_messages(&session, 0), 65_538)
    );
    assert_eq!(SNAPSHOT_LOADS.get(), loads, "reread the entire checkpoint");
    assert_eq!(next.session.messages.len(), 1);
    let cursor = next.cursor.unwrap();
    assert!(
        cursor.ids.capacity() < 66_000,
        "one append doubled the ID vector"
    );
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn cursor_cache_charges_capacity_and_limits_metadata() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress, base) = seed(1);
    let mut cache = Cache::default();
    for i in 0..=MAX_CURSORS {
        cache.remember(&i.to_string(), Some(base.clone()));
    }
    assert_eq!(cache.0.len(), MAX_CURSORS);
    assert!(cache.take("0").is_none());
    for id in ["first", "second", "third"] {
        let mut cursor = base.clone();
        cursor.ids.reserve_exact(MAX_MESSAGES - cursor.ids.len());
        cache.remember(id, Some(cursor));
    }
    assert_eq!(cache.0.len(), 2);
    assert!(cache.take("first").is_none());
    assert!(cache.take("second").is_some());
    // Even with valid peer evidence the last slot is a hard limit.
    let mut cursor = cache.take("third").unwrap();
    cursor.ids = (0..MAX_MESSAGES as u64).collect();
    let progress = SessionProgress {
        uploaded: MAX_MESSAGES,
        ..progress
    };
    session.add_message(Role::Assistant, vec![text("too many")]);
    session.save().unwrap();
    assert!(
        cursor
            .advance(&path, &session.id, session_revision(&path), &progress)
            .is_none()
    );
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn peer_and_pending_replay_only_notices_never_reload_or_rehash_the_snapshot() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress, base) = seed(1);
    let loads = SNAPSHOT_LOADS.get();
    let advance = |cursor, ack: &SessionProgress| {
        let mut next = prepare(
            &path,
            "append-sync",
            session_revision(&path),
            ack,
            Some(cursor),
        )
        .unwrap()
        .unwrap();
        assert!(!next.loaded_snapshot);
        let mut progress = checkpoint(&path, &next);
        progress.turn_notice = next.tail.project(&mut next.messages, next.uploaded, ack);
        (next, progress)
    };

    // The writer ACKs a prompt while the periodic daemon has an older cursor.
    session.provider_key = Some("serverless".into());
    session.route_api_method = Some("claude-oauth@PRIVATE".into());
    session.model = Some("test-model".into());
    session.add_message(Role::User, vec![text("work")]);
    session.save().unwrap();
    let (prompt, ack) = advance(base.clone(), &progress);
    assert_eq!(prompt.messages[0].seq, 2);
    session.record_replay_display_message(
        "error",
        None,
        "selected serverless account has exhausted its usage quota",
    );
    session.save().unwrap();
    let (failure, failed) = advance(base.clone(), &ack);
    assert_eq!(failed.uploaded, ack.uploaded);
    assert_eq!(failed.fingerprint, ack.fingerprint);
    assert_eq!(failure.messages.len(), 1);
    assert_eq!(failure.messages[0].seq, 3);
    assert!(failure.messages[0].text.contains("/model auto-account"));

    // Rebuild the peer's replay-only ACK as well. A later unrelated event
    // should neither resurrect nor drop the acknowledged provisional row.
    session.record_replay_display_message("system", None, "PRIVATE");
    session.save().unwrap();
    let (unrelated, ack) = advance(base, &failed);
    assert!(unrelated.messages.is_empty());
    assert_eq!(ack.turn_notice, failed.turn_notice);

    let omitted = crate::message::video::PREVIEW_OMITTED;
    session.record_replay_display_message("system", None, omitted);
    session.record_replay_display_message("system", None, format!("{omitted} PRIVATE"));
    session.save().unwrap();
    let (preview, ack) = advance(unrelated.cursor.unwrap(), &ack);
    assert_eq!(preview.messages.len(), 1);
    assert_eq!(preview.messages[0].text, omitted);
    assert_eq!(preview.messages[0].seq, 3);
    assert_eq!(ack.uploaded, failed.uploaded);
    assert_eq!(ack.fingerprint, failed.fingerprint);

    session.record_replay_display_message(
        "error",
        Some("PRIVATE".into()),
        "turn failed (502 Bad Gateway): turn execution or persistence failed: hosted turn not replayable: The submitting client could not decode this video. Check the file and install FFmpeg 6 or newer on that device.",
    );
    session.save().unwrap();
    let (video, ack) = advance(preview.cursor.unwrap(), &ack);
    assert_eq!(video.messages.len(), 1);
    let row = &video.messages[0];
    assert_eq!(row.seq, 3);
    assert_eq!(row.role, "system");
    assert!(row.text.contains("video"));
    assert!(row.text.contains("FFmpeg 6 or newer"));
    assert!(row.text.contains("repeat"));
    assert!(!row.text.contains("PRIVATE"));
    assert!(!row.text.contains("502"));
    assert_eq!(ack.uploaded, failed.uploaded);
    assert_eq!(ack.fingerprint, failed.fingerprint);

    session.record_replay_display_message(
        "error",
        Some("PRIVATE".into()),
        "turn failed (409 Conflict): hosted turn not replayable: PRIVATE usage_limit_reached",
    );
    session.save().unwrap();
    let (stopped, ack) = advance(video.cursor.unwrap(), &ack);
    assert_eq!(stopped.messages.len(), 1);
    assert_eq!(stopped.messages[0].seq, 3);
    assert_eq!(
        stopped.messages[0].text,
        "Hosted turn failed (HTTP 409).\nJcode stopped to avoid repeating work. Check the chat and workspace before continuing."
    );
    assert_eq!(ack.fingerprint, failed.fingerprint);

    session.record_replay_display_message("error", None, "PRIVATE /tmp/token <html>secret</html>");
    session.save().unwrap();
    let (generic, ack) = advance(stopped.cursor.unwrap(), &ack);
    assert_eq!(generic.messages.len(), 1);
    assert_eq!(generic.messages[0].seq, 3);
    assert_eq!(
        generic.messages[0].text,
        "Turn stopped.\nCheck the session on the computer for details."
    );
    session.add_message(Role::Assistant, vec![text("recovered")]);
    session.save().unwrap();
    let (reply, ack) = advance(generic.cursor.unwrap(), &ack);
    assert_eq!(reply.messages, wire_messages(&session, 3));
    assert_eq!(ack.turn_notice, None);
    assert_eq!(
        ack.fingerprint,
        Some(wire_fingerprint(&wire_messages(&session, 0), 4))
    );
    assert_eq!(SNAPSHOT_LOADS.get(), loads);
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn only_phone_created_user_sessions_sync_before_the_first_visible_message() -> Result<()> {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    for (phone, debug) in [(true, false), (false, false), (true, true)] {
        let mut session = Session::create(None, None);
        session.created_from_phone = phone;
        session.is_debug = debug;
        let path = crate::session::session_path(&session.id)?;
        let load = |id: &str, progress: &SessionProgress| {
            prepare(&path, id, session_revision(&path), progress, None)
        };
        let mut progress = SessionProgress::default();
        for hidden in [false, true] {
            if hidden {
                session.add_message(Role::User, vec![text("<system-reminder>hidden")]);
            }
            session.save_prepared()?;
            assert!(load("wrong-session", &progress)?.is_none());
            let result = load(&session.id, &progress)?;
            assert_eq!(result.is_some(), phone && !debug);
            if let Some(prepared) = result {
                assert!(prepared.messages.is_empty());
                progress = checkpoint(&path, &prepared);
            }
        }
        session.add_message(Role::User, vec![text("first prompt")]);
        session.save()?;
        let result = load(&session.id, &progress)?;
        assert_eq!(result.is_some(), !debug);
        if let Some(prepared) = result {
            assert_eq!(prepared.messages.len(), 1);
            assert_eq!(prepared.messages[0].seq, 1);
            assert_eq!(prepared.messages[0].text, "first prompt");
        }
    }
    DIRTY_SESSIONS.lock().unwrap().clear();
    Ok(())
}

#[test]
fn journal_append_tracks_metadata_hidden_offsets_and_visible_fingerprints() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, mut progress, mut cursor) = seed(1);
    for pass in 0..3 {
        session.custom_title = Some(format!("rename {pass}"));
        session.working_dir = Some("/fake/repo".into());
        session.model = Some("model".into());
        session.saved = true;
        session.save_label = Some("label".into());
        session.save().unwrap();
        if pass != 0 {
            let video = ContentBlock::Video {
                media_type: "video/webm".into(),
                data: "GkXfow==".into(),
            };
            session.add_message(
                Role::User,
                vec![text("<system-reminder>hidden"), video.clone()],
            );
            session.add_message(Role::Assistant, vec![text("visible tail"), video]);
            session.save().unwrap();
        }
        let next = cursor
            .advance(&path, &session.id, session_revision(&path), &progress)
            .unwrap();
        let canonical = Session::load_from_path(&path).unwrap();
        assert_eq!(next.session.custom_title, canonical.custom_title);
        assert_eq!(next.session.title, canonical.title);
        assert_eq!(next.session.created_at, canonical.created_at);
        assert_eq!(next.session.updated_at, canonical.updated_at);
        assert_eq!(next.session.working_dir, canonical.working_dir);
        assert_eq!(next.session.model, canonical.model);
        assert_eq!(next.session.saved, canonical.saved);
        assert_eq!(next.session.save_label, canonical.save_label);
        assert_eq!(next.uploaded, canonical.messages.len());
        assert_eq!(next.messages, wire_messages(&canonical, progress.uploaded));
        if pass != 0 {
            assert_eq!(next.messages.len(), 1);
            assert_eq!(next.messages[0].images[0].media_type, "video/webm");
        }
        assert_eq!(
            next.fingerprint,
            wire_fingerprint(&wire_messages(&canonical, 0), next.uploaded)
        );
        progress = checkpoint(&path, &next);
        cursor = next.cursor.unwrap();
    }
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn peer_ack_covers_only_the_verified_part_of_the_tail() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress, cursor) = seed(1);
    let unchanged = cursor
        .clone()
        .advance(&path, &session.id, session_revision(&path), &progress)
        .unwrap();
    assert!(unchanged.messages.is_empty());
    assert!(unchanged.session.messages.is_empty());
    assert_eq!(unchanged.session.title, session.title);

    session.add_message(Role::Assistant, vec![text("uploaded elsewhere")]);
    session.add_message(Role::User, vec![text("<system-reminder>hidden")]);
    session.save().unwrap();
    let peer = cursor
        .clone()
        .advance(&path, &session.id, session_revision(&path), &progress)
        .unwrap();
    let ack = checkpoint(&path, &peer);
    session.add_message(Role::Assistant, vec![text("not uploaded")]);
    session.save().unwrap();
    let revision = session_revision(&path);
    let delta = cursor
        .clone()
        .advance(&path, &session.id, revision, &ack)
        .unwrap();
    assert_eq!(delta.messages, wire_messages(&session, ack.uploaded));
    assert_eq!(delta.messages[0].seq, 4);
    assert_eq!(delta.session.messages.len(), 3);
    assert_eq!(
        delta.fingerprint,
        wire_fingerprint(&wire_messages(&session, 0), 5)
    );
    for malformed in [
        SessionProgress {
            fingerprint: ack.fingerprint.map(|v| !v),
            ..ack.clone()
        },
        SessionProgress {
            uploaded: ack.uploaded - 1,
            ..ack.clone()
        },
        SessionProgress {
            revision: ack.revision.map(|mut r| {
                r[3] -= 1;
                r
            }),
            ..ack.clone()
        },
        SessionProgress {
            revision: ack.revision.map(|mut r| {
                r[3] = u64::MAX;
                r
            }),
            ..ack.clone()
        },
    ] {
        assert!(
            cursor
                .clone()
                .advance(&path, &session.id, revision, &malformed)
                .is_none()
        );
    }
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn sampled_peer_revision_can_precede_the_verified_ack_by_whole_entries() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress, base) = seed(1);
    session.add_message(Role::Assistant, vec![text("already observed")]);
    session.save().unwrap();
    let sampled = session_revision(&path);
    let warm = base
        .clone()
        .advance(&path, &session.id, sampled, &progress)
        .unwrap()
        .cursor
        .unwrap();
    // Older writers stat before loading the snapshot, then include the newer
    // journal in both the HTTP payload and its successful count and digest.
    session.add_message(Role::User, vec![text("late question")]);
    session.save().unwrap();
    session.add_message(Role::Assistant, vec![text("late answer")]);
    session.add_message(Role::User, vec![text("<system-reminder>hidden")]);
    session.save().unwrap();
    let mut ack = SessionProgress {
        revision: Some(sampled),
        uploaded: session.messages.len(),
        fingerprint: Some(wire_fingerprint(
            &wire_messages(&session, 0),
            session.messages.len(),
        )),
        ..progress.clone()
    };
    let latest = session_revision(&path);
    assert!(latest[3] > sampled[3]);
    let full = warm
        .clone()
        .advance(&path, &session.id, latest, &ack)
        .expect("verified peer ACK");
    assert!(full.messages.is_empty());
    assert_eq!(full.session.messages.len(), 3);
    session.add_message(Role::Assistant, vec![text("not yet uploaded")]);
    session.save().unwrap();
    let revision = session_revision(&path);
    let delta = prepare(&path, &session.id, revision, &ack, Some(base.clone()))
        .unwrap()
        .unwrap();
    assert!(!delta.loaded_snapshot);
    assert_eq!(delta.session.messages.len(), 5);
    assert_eq!(delta.messages, wire_messages(&session, ack.uploaded));
    assert_eq!(
        delta.fingerprint,
        wire_fingerprint(&wire_messages(&session, 0), session.messages.len())
    );
    // A count just before the hidden row has the very same digest but is not
    // a complete journal entry. A broken original boundary is invalid too.
    for bad in [
        SessionProgress {
            uploaded: ack.uploaded - 1,
            ..ack.clone()
        },
        SessionProgress {
            uploaded: usize::MAX,
            ..ack.clone()
        },
        SessionProgress {
            fingerprint: progress.fingerprint,
            ..ack.clone()
        },
        SessionProgress {
            revision: Some([sampled[0], sampled[1], sampled[2], sampled[3] - 1]),
            ..ack.clone()
        },
    ] {
        assert!(
            base.clone()
                .advance(&path, &session.id, revision, &bad)
                .is_none()
        );
    }
    ack.revision = progress.revision;
    assert!(base.advance(&path, &session.id, revision, &ack).is_some());
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn checkpoint_rollover_append_does_not_reload_the_snapshot() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress) = long_snapshot(5000, 3600);
    let cursor = projection::prepare(&path, &session.id, session_revision(&path), &progress)
        .unwrap()
        .cursor
        .unwrap();
    session.add_message(
        Role::Assistant,
        vec![text("crossing the checkpoint threshold")],
    );
    session.save().unwrap();
    let journal = crate::session::session_journal_path_from_snapshot(&path);
    let line = std::fs::read(&journal).unwrap();
    // Reproduce the interval between the append and atomic replacement.
    let mut bytes = vec![b' '; 512 * 1024];
    bytes.extend_from_slice(&line);
    std::fs::write(&journal, &bytes).unwrap();
    let revision = session_revision(&path);
    let loads = SNAPSHOT_LOADS.get();
    for previous in [Some(cursor), None] {
        let next = prepare(&path, &session.id, revision, &progress, previous)
            .unwrap()
            .unwrap();
        assert_eq!(SNAPSHOT_LOADS.get(), loads, "loaded the entire checkpoint");
        assert_eq!(next.messages, wire_messages(&session, progress.uploaded));
        assert_eq!(next.cursor.unwrap().revision, revision);
    }
    assert!(journal_bytes(&path, u64::MAX).is_none());
    assert!(journal_bytes(&path, revision[3] + 1).is_none());
    std::fs::write(&journal, [bytes.as_slice(), b"\n"].concat()).unwrap();
    assert!(journal_bytes(&path, revision[3]).is_none());
    std::fs::write(&journal, vec![b'\n'; 1024 * 1024 + 1]).unwrap();
    assert!(journal_bytes(&path, 1024 * 1024 + 1).is_none());
    std::fs::write(&journal, &bytes[..bytes.len() - 1]).unwrap();
    assert!(journal_bytes(&path, revision[3] - 1).is_none());
    DIRTY_SESSIONS.lock().unwrap().clear();
}

fn long_snapshot(rows: usize, bytes: usize) -> (Session, PathBuf, SessionProgress) {
    let mut session = Session::create_with_id("cold-ack".into(), None, Some("large".into()));
    session.is_debug = false;
    session.add_message(Role::User, vec![text("first")]);
    let hidden = format!("<system-reminder>{}</system-reminder>", "x".repeat(bytes));
    session.add_message(Role::User, vec![text(&hidden)]);
    for i in 2..rows {
        let mut row = session.messages[1].clone();
        row.id = format!("id-{i}");
        session.messages.push(row);
    }
    session.add_message(Role::Assistant, vec![text("let example = vec![1, 2];")]);
    session.save().unwrap();
    let path = crate::session::session_path(&session.id).unwrap();
    let progress = SessionProgress {
        uploaded: session.messages.len(),
        wire_version: WIRE_VERSION,
        fingerprint: Some(wire_fingerprint(
            &wire_messages(&session, 0),
            session.messages.len(),
        )),
        revision: Some(session_revision(&path)),
        ..Default::default()
    };
    (session, path, progress)
}

#[test]
fn large_checkpoint_projection_matches_replay_and_resumes_on_another_append() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress) = long_snapshot(5000, 3600);
    session.custom_title = Some("保留 ✓".into());
    session.add_message(Role::User, vec![text("next")]);
    session.save().unwrap();
    session.record_replay_display_message("error", None, "PRIVATE");
    session.save().unwrap();
    let rev = session_revision(&path);
    assert!(rev[3] > 0);
    let canonical = Session::load_from_path(&path).unwrap();
    let expected = incremental_messages(&canonical, &progress);
    let loads = SNAPSHOT_LOADS.get();
    let mut prepared = prepare(&path, &session.id, rev, &progress, None)
        .unwrap()
        .unwrap();
    assert_eq!(SNAPSHOT_LOADS.get(), loads);
    assert!(prepared.loaded_snapshot);
    assert_eq!(prepared.uploaded, canonical.messages.len());
    assert_eq!(prepared.session.messages.len(), commits::OBSERVATION_ROWS);
    assert_eq!(
        prepared.session.messages[0].id,
        canonical.messages[prepared.uploaded - commits::OBSERVATION_ROWS].id
    );
    assert_eq!(prepared.session.updated_at, canonical.updated_at);
    assert_eq!(prepared.session.custom_title, canonical.custom_title);
    assert_eq!(prepared.messages, expected.0);
    assert_eq!(prepared.fingerprint, expected.1);
    let mut next = checkpoint(&path, &prepared);
    next.turn_notice = prepared
        .tail
        .project(&mut prepared.messages, prepared.uploaded, &progress);
    assert!(next.turn_notice.is_some());
    assert!(
        prepared
            .messages
            .last()
            .unwrap()
            .text
            .contains("Turn stopped")
    );
    session.add_message(Role::Assistant, vec![text("next reply")]);
    session.save().unwrap();
    let appended = prepare(
        &path,
        &session.id,
        session_revision(&path),
        &next,
        prepared.cursor,
    )
    .unwrap()
    .unwrap();
    assert!(!appended.loaded_snapshot);
    assert_eq!(appended.messages, wire_messages(&session, next.uploaded));
    assert_eq!(
        appended.fingerprint,
        wire_fingerprint(&wire_messages(&session, 0), session.messages.len())
    );
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn cold_scan_can_follow_a_concurrent_append_without_loading_the_transcript() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress) = long_snapshot(5000, 3600);
    // The scheduler observed the checkpoint before the writer appended. A
    // cold scan of a long transcript can outlast several such writes.
    let sampled = session_revision(&path);
    assert_eq!(sampled[3], 0);
    session.add_message(Role::User, vec![text("during the scan")]);
    session.save().unwrap();
    let latest = session_revision(&path);
    assert!(latest[3] > 0);
    let loads = SNAPSHOT_LOADS.get();
    let result = prepare(&path, &session.id, sampled, &progress, None)
        .unwrap()
        .unwrap();
    assert_eq!(SNAPSHOT_LOADS.get(), loads);
    let cursor = result.cursor.as_ref().unwrap();
    assert_eq!(cursor.revision, latest);
    assert_eq!(result.messages, wire_messages(&session, progress.uploaded));
    let next = checkpoint(&path, &result);
    session.add_message(Role::Assistant, vec![text("after the scan")]);
    session.save().unwrap();
    // Unlike the empty offset, a nonempty prefix used to require EOF even
    // before the scan began. The writer can append between stat and open.
    let advanced = session_revision(&path);
    assert!(advanced[3] > latest[3] && latest[3] > 0);
    for prior in [None, result.cursor.clone()] {
        let cold = prior.is_none();
        let prepared = prepare(&path, &session.id, latest, &next, prior)
            .unwrap()
            .unwrap();
        assert_eq!(SNAPSHOT_LOADS.get(), loads, "stale queued revision");
        assert_eq!(prepared.loaded_snapshot, cold);
        assert_eq!(prepared.cursor.unwrap().revision, advanced);
        assert_eq!(prepared.messages, wire_messages(&session, next.uploaded));
    }
    assert!(journal_prefix(&path, latest[3] - 1).is_none());
    let mut prefix = journal_prefix(&path, latest[3]).unwrap();
    assert!(prefix.1);
    let mut replaced = latest;
    replaced[0] ^= 1;
    assert!(follow_journal(&path, &mut replaced, prefix.clone()).is_none());
    prefix.0[0] ^= 1;
    let mut unchanged = latest;
    assert!(follow_journal(&path, &mut unchanged, prefix).is_none());
    assert_eq!(unchanged, latest);
    let fast = prepare(
        &path,
        &session.id,
        session_revision(&path),
        &next,
        result.cursor,
    )
    .unwrap()
    .unwrap();
    assert!(!fast.loaded_snapshot);
    assert_eq!(fast.messages, wire_messages(&session, next.uploaded));
    let journal = crate::session::session_journal_path_from_snapshot(&path);
    let bytes = std::fs::read(&journal).unwrap();
    std::fs::write(&journal, &bytes[..bytes.len() - 1]).unwrap();
    assert!(projection::prepare(&path, &session.id, sampled, &progress).is_none());
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn large_checkpoint_projection_refuses_stale_data_before_recovery() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress) = long_snapshot(5000, 3600);
    let attempt = |ack| projection::prepare(&path, "cold-ack", session_revision(&path), ack);
    assert!(attempt(&progress).is_some());
    let mut wrong = progress.clone();
    wrong.fingerprint = Some(progress.fingerprint.unwrap() ^ 1);
    assert!(attempt(&wrong).is_none());
    let mut wrong = progress.clone();
    wrong.uploaded += 1;
    assert!(attempt(&wrong).is_none());
    session.append_stored_message(session.messages[4].clone());
    session.save().unwrap();
    let journal = crate::session::session_journal_path_from_snapshot(&path);
    assert!(
        attempt(&progress).is_none(),
        "duplicate requires canonical repair"
    );
    let data = std::fs::read(&journal).unwrap();
    std::fs::write(&journal, &data[..data.len() - 1]).unwrap();
    assert!(attempt(&progress).is_none(), "torn journal");
    let mut entry: serde_json::Value = serde_json::from_slice(&data).unwrap();
    entry["append_messages"][0]["id"] = "new-unique-id".into();
    let save = |entry: &serde_json::Value| std::fs::write(&journal, format!("{entry}\n")).unwrap();
    save(&entry);
    assert!(attempt(&progress).is_some());
    entry["meta"]["is_debug"] = true.into();
    save(&entry);
    assert!(attempt(&progress).is_none());
    entry["meta"]["is_debug"] = false.into();
    entry["append_messages"][0]["role"] = "assistant".into();
    entry["append_messages"][0]["content"] = serde_json::json!([text("![future](missing.png)")]);
    save(&entry);
    assert!(
        attempt(&progress).is_none(),
        "must re-evaluate external images"
    );
    entry["append_messages"][0]["content"] = serde_json::json!([ContentBlock::Image {
        media_type: "image/png".into(),
        data: "AAAA".into()
    }]);
    save(&entry);
    assert!(attempt(&progress).is_none(), "must preserve image decay");
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn journal_rejects_unconfirmed_progress_duplicate_ids_debug_and_mutable_images() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress, cursor) = seed(1);
    session.add_message(Role::Assistant, vec![text("tail")]);
    session.save().unwrap();
    let revision = session_revision(&path);
    for invalid in [
        SessionProgress {
            fingerprint: None,
            ..progress.clone()
        },
        SessionProgress {
            uploaded: 0,
            ..progress.clone()
        },
        SessionProgress {
            revision: None,
            ..progress.clone()
        },
        SessionProgress {
            wire_version: WIRE_VERSION - 1,
            ..progress.clone()
        },
    ] {
        assert!(
            cursor
                .clone()
                .advance(&path, &session.id, revision, &invalid)
                .is_none()
        );
    }
    session.append_stored_message(session.messages[0].clone());
    session.save().unwrap();
    assert!(
        cursor
            .clone()
            .advance(&path, &session.id, session_revision(&path), &progress)
            .is_none()
    );
    let prepared = prepare(
        &path,
        &session.id,
        session_revision(&path),
        &progress,
        Some(cursor),
    )
    .unwrap()
    .unwrap();
    assert_eq!(prepared.uploaded, 3);
    let progress = checkpoint(&path, &prepared);
    session.add_message(Role::Assistant, vec![text("![mutable](missing.png)")]);
    session.save().unwrap();
    let prepared = prepare(
        &path,
        &session.id,
        session_revision(&path),
        &progress,
        prepared.cursor,
    )
    .unwrap()
    .unwrap();
    assert!(prepared.cursor.is_none());
    session.is_debug = true;
    session.save().unwrap();
    assert!(
        prepare(&path, &session.id, session_revision(&path), &progress, None)
            .unwrap()
            .is_none()
    );
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
fn journal_rejects_rewritten_prefix_and_same_size_same_mtime_snapshot() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress, cursor) = seed(1);
    session.add_message(Role::Assistant, vec![text("old tail")]);
    session.save().unwrap();
    let next = cursor
        .advance(&path, &session.id, session_revision(&path), &progress)
        .unwrap();
    let progress = checkpoint(&path, &next);
    let cursor = next.cursor.unwrap();
    let journal = crate::session::session_journal_path_from_snapshot(&path);
    let original = std::fs::read_to_string(&journal).unwrap();
    session.add_message(Role::User, vec![text("new prompt")]);
    session.save().unwrap();
    let appended = std::fs::read_to_string(&journal).unwrap();
    assert!(appended.starts_with(&original));
    std::fs::write(&journal, appended.replace("old tail", "rewritten")).unwrap();
    assert!(
        cursor
            .clone()
            .advance(&path, &session.id, session_revision(&path), &progress)
            .is_none()
    );
    std::fs::write(&journal, appended).unwrap();
    let modified = path.metadata().unwrap().modified().unwrap();
    let bytes = std::fs::read_to_string(&path)
        .unwrap()
        .replace("initial", "changed");
    storage::write_bytes(&path, bytes.as_bytes()).unwrap();
    std::fs::File::open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(session_revision(&path)[..2], cursor.revision[..2]);
    let replay = prepare(
        &path,
        &session.id,
        session_revision(&path),
        &progress,
        Some(cursor),
    )
    .unwrap()
    .unwrap();
    assert_eq!(replay.messages[0].seq, 0);
    assert_eq!(replay.messages[0].text, "changed");
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "paired physical-memory test on a generated 70K-row mobile checkpoint"]
fn benchmark_acknowledged_snapshot_projection() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress) = long_snapshot(70_929, 3900);
    let id = session.id.clone();
    session.add_message(Role::Assistant, vec![text("the only new row")]);
    session.save().unwrap();
    let revision = session_revision(&path);
    let oracle = wire_messages(&session, progress.uploaded);
    let fingerprint = wire_fingerprint(&wire_messages(&session, 0), session.messages.len());
    drop(session);
    let sample = || {
        let read = |file, prefix: &str| {
            std::fs::read_to_string(file)
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix(prefix))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        (
            read("/proc/self/smaps_rollup", "Pss:"),
            read("/proc/self/io", "rchar:"),
        )
    };
    eprintln!(
        "snapshot_bytes={} rows={} journal_bytes={}",
        path.metadata().unwrap().len(),
        progress.uploaded,
        revision[3]
    );
    let mut cursor = None;
    for mode in ["stream", "journal", "full", "full", "stream", "journal"] {
        let (before, input) = sample();
        let then = Instant::now();
        let held = match mode {
            "full" => {
                let session = Session::load_from_path(&path).unwrap();
                let rendered = incremental_messages(&session, &progress);
                assert_eq!(rendered.0, oracle);
                assert_eq!(rendered.1, fingerprint);
                session
            }
            "stream" => {
                let p = projection::prepare(&path, &id, revision, &progress).unwrap();
                assert_eq!(p.messages, oracle);
                assert_eq!(p.fingerprint, fingerprint);
                cursor = p.cursor;
                p.session
            }
            _ => {
                let ack = SessionProgress {
                    uploaded: progress.uploaded + 1,
                    revision: Some(revision),
                    fingerprint: Some(fingerprint),
                    ..progress.clone()
                };
                let p = cursor
                    .take()
                    .unwrap()
                    .advance(&path, &id, revision, &ack)
                    .unwrap();
                assert_eq!(p.fingerprint, fingerprint);
                assert!(p.messages.is_empty());
                p.session
            }
        };
        let us = then.elapsed().as_micros();
        let (during, total) = sample();
        let retained = held.messages.len();
        drop(held);
        let (after, _) = sample();
        eprintln!(
            "mode={mode} retained={retained} read_bytes={} us={us} pss_kib_before={before} during={during} after={after}",
            total - input
        );
    }
    DIRTY_SESSIONS.lock().unwrap().clear();
}

#[test]
#[ignore = "paired synthetic 84 MiB snapshot with a journal append"]
fn benchmark_large_snapshot_append() {
    let _lock = storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (mut session, path, progress, cursor) = seed(84);
    session.add_message(Role::Assistant, vec![text("newly persisted tail")]);
    session.save().unwrap();
    drop(session);
    let revision = session_revision(&path);
    let mut samples = [Vec::new(), Vec::new()];
    for pair in 0..7 {
        let mut output = Vec::new();
        for mode in [pair % 2, (pair + 1) % 2] {
            let previous = (mode == 1).then(|| cursor.clone());
            let start = Instant::now();
            let result = if mode == 0 {
                let session = Session::load_from_path(&path).unwrap();
                incremental_messages(&session, &progress)
            } else {
                let fast = prepare(&path, "append-sync", revision, &progress, previous)
                    .unwrap()
                    .unwrap();
                assert_eq!(fast.session.messages.len(), 1, "must not fall back");
                (fast.messages, fast.fingerprint)
            };
            samples[mode].push(start.elapsed().as_micros());
            output.push(result);
        }
        assert_eq!(output[0], output[1]);
    }
    for times in &mut samples {
        times.sort_unstable();
    }
    eprintln!(
        "synthetic snapshot_bytes={} journal_bytes={} paired append median us: full={} journal={}",
        path.metadata().unwrap().len(),
        revision[3],
        samples[0][3],
        samples[1][3]
    );
    DIRTY_SESSIONS.lock().unwrap().clear();
}
