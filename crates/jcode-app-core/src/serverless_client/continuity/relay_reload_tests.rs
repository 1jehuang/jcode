use super::*;
use crate::serverless_client::HostedTurnKey;
use std::fs;
use std::path::PathBuf;

pub(crate) fn released(f: &Fixture) -> Result<PathBuf> {
    let mut saved = interrupted_with_interleaves(f)?;
    let cwd = f._sandbox.root().to_owned();
    saved.working_dir = Some(cwd.display().to_string());
    saved.runtime = Some("serverless".into());
    saved.mark_closed();
    saved.save()?;
    Ok(cwd)
}

#[tokio::test]
async fn relay_requires_exact_route_cursor_and_ordered_human_receipts() -> Result<()> {
    let f = Fixture::new().await?;
    let cwd = released(&f)?;
    let open = || Recovery::for_relay_reload(SID, &cwd);
    let digest = open()?.2;
    assert_eq!(open()?.2, digest);
    assert!(Recovery::for_relay_reload(SID, &cwd.join("other")).is_err());
    for (key, value) in [
        (SERVERLESS_TENANT_ENV, "other"),
        (SERVERLESS_URL_ENV, "https://other.invalid"),
        (SERVERLESS_PROVIDER_ENV, "worker"),
        ("JCODE_SERVERLESS_VAULT_READ_ONLY", "1"),
        ("JCODE_MOBILE_EXECUTION", "1"),
    ] {
        let _other = EnvVarGuard::set(key, value);
        assert!(open().is_err(), "{key}");
    }

    let cursor = path(SID)?;
    let original = fs::read(&cursor)?;
    for (key, value) in [
        ("refresh", json!(FIRST)),
        (
            "fence",
            json!({"unknown":{"turn_id":FIRST,"code":"abcdef123456"}}),
        ),
        ("fence", json!({"acknowledged":{"turn_id":FIRST}})),
        ("declined", json!(FIRST)),
        ("pending", Value::Null),
    ] {
        let mut edited: Value = serde_json::from_slice(&original)?;
        edited[key] = value;
        fs::write(&cursor, edited.to_string())?;
        assert!(open().is_err(), "{key}");
    }
    fs::write(&cursor, &original)?;
    let proof = cursor.with_extension("interleaves.json");
    let exact = fs::read(&proof)?;
    let mut reordered: Value = serde_json::from_slice(&exact)?;
    reordered["rows"].as_array_mut().unwrap().reverse();
    fs::write(&proof, reordered.to_string())?;
    assert!(open().is_err());
    fs::remove_file(&proof)?;
    assert!(open().is_err());
    fs::write(&proof, &exact)?;
    assert_eq!(open()?.2, digest);

    let mut s = Session::load(SID)?;
    s.add_message(
        Role::User,
        Message::user("not a witnessed injection").content,
    );
    s.save()?;
    assert!(open().is_err());
    assert_eq!(fs::read(&cursor)?, original);
    assert_eq!(fs::read(&proof)?, exact);
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn only_a_detached_waiting_cursor_delays_the_pinned_reopen() -> Result<()> {
    use std::io::Write;
    let f = Fixture::new().await?;
    released(&f)?;
    let key = HostedTurnKey::for_session(SID);
    let mut file = key.reserve_local_resume().unwrap();
    let wait = || Recovery::waited_for_retiring_reader(SID);
    assert!(!wait().await, "no waiting witness");
    let path = path(SID)?;
    let mut cursor: Cursor = serde_json::from_slice(&fs::read(&path)?)?;
    cursor.fence = Some(Fence::Waiting);
    cursor.save(SID)?;
    let saved = fs::read(&path)?;
    {
        let _other = EnvVarGuard::set(SERVERLESS_TENANT_ENV, "other");
        assert!(!wait().await);
    }
    let marker = crate::storage::active_pids_dir().unwrap().join(SID);
    fs::create_dir_all(marker.parent().unwrap())?;
    fs::write(&marker, "123")?;
    assert!(!wait().await);
    fs::remove_file(marker)?;
    file.write_all(FIRST.as_bytes())?;
    assert!(
        !wait().await,
        "a submission marker is not a sleeping reader"
    );
    assert_eq!(file.metadata()?.len(), FIRST.len() as u64);
    file.set_len(0)?;
    let mut waiting = std::pin::pin!(wait());
    assert!(futures::poll!(&mut waiting).is_pending());
    assert!(key.reserve_local_resume().is_err());
    drop(file);
    assert!(tokio::time::timeout(Duration::from_secs(2), waiting).await?);
    assert!(!wait().await);
    assert_eq!(key.reserve_local_resume().unwrap().metadata()?.len(), 0);
    assert_eq!(fs::read(path)?, saved);
    Ok(())
}

#[tokio::test]
async fn relay_requires_a_real_lock_with_no_predecessor_and_absent_markers() -> Result<()> {
    use std::io::Write;
    let f = Fixture::new().await?;
    let cwd = released(&f)?;
    let open = || Recovery::for_relay_reload(SID, &cwd);
    let key = HostedTurnKey::for_session(SID);
    let (mut reader, snapshot, _) = open()?;
    assert!(key.reserve_local_resume().is_err());
    for dir in [
        crate::storage::active_pids_dir(),
        crate::storage::streaming_pids_dir(),
    ] {
        let dir = dir.unwrap();
        fs::create_dir_all(&dir)?;
        let marker = dir.join(SID);
        for value in [std::process::id().to_string(), "bad".into(), String::new()] {
            fs::write(&marker, &value)?;
            assert!(reader.recheck_relay(&snapshot).is_err());
            assert_eq!(fs::read_to_string(&marker)?, value);
        }
        fs::remove_file(&marker)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("absent"), &marker)?;
            assert!(reader.recheck_relay(&snapshot).is_err());
            fs::remove_file(&marker)?;
        }
    }
    reader.recheck_relay(&snapshot)?;
    drop(reader);
    let mut busy = key.reserve_local_resume().unwrap();
    assert!(open().is_err());
    busy.write_all(FIRST.as_bytes())?;
    drop(busy);
    // Even the *matching* previous turn would require an actual takeover.
    assert!(open().is_err());
    let file = key.reserve_local_resume().unwrap();
    assert_eq!(file.metadata()?.len(), FIRST.len() as u64);
    file.set_len(1)?;
    drop(file);
    assert!(open().is_err());
    assert_eq!(key.reserve_local_resume().unwrap().metadata()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn relay_never_repairs_a_snapshot_or_arms_saved_input() -> Result<()> {
    let f = Fixture::new().await?;
    let cwd = released(&f)?;
    let open = || Recovery::for_relay_reload(SID, &cwd);
    let dir = crate::storage::jcode_dir()?.join("pending-soft-interrupts");
    fs::create_dir_all(&dir)?;
    let queue = dir.join(format!("{SID}.json"));
    let passive = json!({"content":"notice", "urgent":false, "source":"background_task"});
    fs::write(&queue, json!([passive]).to_string())?;
    let digest = open()?.2;
    for (key, value) in [
        ("source", json!("user")),
        ("source", json!("jarvis_user")),
        ("source", json!("system")),
        ("urgent", json!(true)),
        ("client_id", json!("other")),
        ("images", json!([["image/png", "data"]])),
    ] {
        let mut input = passive.clone();
        input[key] = value;
        let saved = json!([passive, input]).to_string();
        fs::write(&queue, &saved)?;
        assert!(open().is_err(), "{key}");
        assert_eq!(fs::read_to_string(&queue)?, saved);
    }
    fs::remove_file(&queue)?;
    assert_eq!(open()?.2, digest);
    let journal = crate::session::session_journal_path(SID)?;
    let saved = fs::read(&journal).unwrap_or_default();
    let corrupt = [saved.as_slice(), b"{incomplete\n"].concat();
    fs::write(&journal, &corrupt)?;
    assert!(open().is_err());
    assert_eq!(fs::read(&journal)?, corrupt);
    fs::write(&journal, saved)?;
    let snapshot = crate::session::session_path(SID)?;
    fs::copy(&snapshot, snapshot.with_extension("bak"))?;
    fs::write(&snapshot, b"invalid")?;
    assert!(open().is_err());
    assert_eq!(fs::read(&snapshot)?, b"invalid");
    Ok(())
}

#[tokio::test]
async fn relay_get_accepts_only_the_same_active_or_exact_desktop_commit() -> Result<()> {
    let f = Fixture::new().await?;
    let cwd = released(&f)?;
    let (reader, s, _) = Recovery::for_relay_reload(SID, &cwd)?;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let mut different = active.clone();
    different["active_turn_id"] = SECOND.into();
    let mut other = snapshot("ready", &[(FIRST, false)]);
    other["tenant_id"] = "other".into();
    let cursor = fs::read(path(SID)?)?;
    for (reply, expected) in [
        (different, false),
        (other, false),
        (blocked("unknown_outcome", Some(FIRST)), false),
        (blocked("failed", Some(FIRST)), false),
        (snapshot("ready", &[(FIRST, true)]), false),
        (snapshot("ready", &[(FIRST, false), (SECOND, true)]), false),
        (active, true),
        (snapshot("ready", &[(FIRST, false)]), true),
    ] {
        let body = reply.to_string();
        let (served, result) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(
                f.respond("/continuity", "200 OK", &body),
                reader.authenticate_reload(&s)
            )
        })
        .await?;
        served?;
        assert_eq!(result.is_ok(), expected);
        assert_eq!(fs::read(path(SID)?)?, cursor);
    }
    Ok(())
}
