use super::super::UsageRecords;
use super::*;
use serde_json::json;

async fn status(root: &Path, usage: &UsageRecords) -> Vec<SessionUsageSnapshot> {
    let mut rows = usage.snapshot(true);
    annotate(root.into(), usage.projection.clone(), &mut rows)
        .await
        .unwrap();
    rows
}

fn example(root: &Path, tenant: &str) -> Update {
    let mut usage = UsageRecords::load(root);
    usage.submitted(tenant, "same", "private prompt", None, None, None);
    usage.served_error(tenant, "same", "502 Bad Gateway", "provider failed");
    let row = &usage.rows[&(tenant.to_owned(), "same".to_owned())].row;
    Update {
        tenant_id: tenant.into(),
        session_id: "same".into(),
        occurrence_id: row.last_error.as_ref().unwrap().occurrence_id.clone(),
        action: Action::Resolve("abcdef1: verified on canary".into()),
    }
}

#[tokio::test]
async fn draining_errors_reach_admin_copies_but_not_the_ledger() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let old = example(root, "open");
    let mut owner = UsageRecords::load(root);
    owner.submitted("clean", "same", "initial", None, None, None);
    let front = UsageRecords::load(root);
    let ledger = front.snapshot(true);
    assert_eq!(status(root, &front).await, ledger);

    // Same text and second, distinct occurrence, neither resolved.
    owner.served_error("open", "same", "502 Bad Gateway", "provider failed");
    let key = ("open".into(), "same".into());
    let mut record = owner.rows.remove(&key).unwrap();
    record.row.last_error.as_mut().unwrap().at_unix_s =
        ledger[1].last_error.as_ref().unwrap().at_unix_s;
    owner.store(key, record);
    owner.served_error("clean", "same", "500", "first error");
    owner.submitted("new", "same", "private", None, None, None);
    owner.served_error("new", "same", "503", "new session");
    for _ in 0..2 {
        assert_eq!(status(root, &front).await, owner.snapshot(true));
    }
    assert!(!old.apply(root).unwrap());
    owner.served_error("open", "same", "504", "changed again");
    assert_eq!(status(root, &front).await, owner.snapshot(true));
    assert_eq!(front.snapshot(true), ledger);
    assert!(front.snapshot(false).iter().all(|r| r.last_error.is_none()));
}

#[tokio::test]
async fn cold_status_rejects_invalid_replacements_and_recovers_after_directory_loss() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cold = UsageRecords::load(root);
    assert!(status(root, &cold).await.is_empty());
    assert!(example(root, "a").apply(root).unwrap());
    let warm = UsageRecords::load(root);
    let dir = &cold.dir;
    let name = record_name("a", "same");
    let file = dir.join(&name);
    let replace = |bytes: String| {
        use std::io::Write;
        let mut tmp = tempfile::NamedTempFile::new_in(dir).unwrap();
        tmp.write_all(bytes.as_bytes()).unwrap();
        tmp.persist(&file).unwrap();
    };
    let original = fs::read_to_string(&file).unwrap();
    let first = status(root, &cold).await;
    assert!(first[0].last_error.as_ref().unwrap().resolution.is_some());

    fs::rename(dir, root.join("previous")).unwrap();
    assert!(status(root, &cold).await.is_empty());
    fs::create_dir(dir).unwrap();
    for invalid in [
        "{".into(),
        original.replace("\"a\"", "\"b\""),
        format!("{original}{}", " ".repeat(65536)),
    ] {
        replace(invalid);
        assert!(status(root, &cold).await.is_empty());
        let error = status(root, &warm).await.remove(0).last_error.unwrap();
        assert!(error.resolution.is_none() && error.occurrence_id.is_empty());
    }
    #[cfg(unix)]
    {
        fs::remove_file(&file).unwrap();
        let target = root.join("previous").join(&name);
        std::os::unix::fs::symlink(&target, &file).unwrap();
        assert!(status(root, &cold).await.is_empty());
        fs::remove_file(&file).unwrap();
        fs::hard_link(target, &file).unwrap();
        assert!(status(root, &cold).await.is_empty());
        fs::remove_file(&file).unwrap();
    }
    let mut restored: serde_json::Value = serde_json::from_str(&original).unwrap();
    restored["row"]["last_error"] = json!({"at_unix_s":42,"message":"hf_0123456789abcdefghijklmnop",
        "resolution":{"fix":"untrusted","at_unix_s":43}});
    replace(restored.to_string());
    let error = status(root, &cold).await.remove(0).last_error.unwrap();
    assert_eq!(error.message, "hf_[redacted]");
    assert!(error.resolution.is_none() && valid_id(&error.occurrence_id));
}

#[tokio::test]
async fn failed_local_write_beats_an_older_resolved_file_even_on_a_tie() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert!(example(root, "a").apply(root).unwrap());
    let mut front = UsageRecords::load(root);
    let file = front.dir.join(record_name("a", "same"));
    let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    // A directory at the destination reliably fails the atomic persist even as root.
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    front.served_error("a", "same", "502", "not persisted");
    let local = front.snapshot(true);
    fs::remove_dir(&file).unwrap();
    old["row"]["last_error"]["at_unix_s"] = json!(local[0].last_error.as_ref().unwrap().at_unix_s);
    fs::write(file, old.to_string()).unwrap();
    assert_eq!(status(root, &front).await, local);
    front.refresh("a", "same");
    assert!(front.projection.unsaved.is_empty());
    assert!(
        status(root, &front).await[0]
            .last_error
            .as_ref()
            .unwrap()
            .resolution
            .is_some()
    );
}

#[tokio::test]
async fn legacy_resolutions_survive_restarts_success_and_other_tenants() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for tenant in ["first", "second"] {
        example(root, tenant);
        let file = root
            .join("gateway-session-usage")
            .join(record_name(tenant, "same"));
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        record["row"]["last_error"] = json!({"at_unix_s":42, "message":"502: same"});
        fs::write(file, record.to_string()).unwrap();
    }
    let mut usage = UsageRecords::load(root);
    let rows = usage.snapshot(true);
    let id = |i: usize| rows[i].last_error.as_ref().unwrap().occurrence_id.clone();
    assert_ne!(id(0), id(1));
    let change = |tenant: &str, action| Update {
        tenant_id: tenant.into(),
        session_id: "same".into(),
        occurrence_id: id(0),
        action,
    };
    assert!(
        !change("second", Action::Resolve("wrong".into()))
            .apply(root)
            .unwrap()
    );
    let resolve = || {
        change("first", Action::Resolve("abc1234".into()))
            .apply(root)
            .unwrap()
    };
    assert!(resolve() && resolve());
    assert!(
        !change("first", Action::Resolve("overwrite".into()))
            .apply(root)
            .unwrap()
    );
    usage.submitted("first", "same", "next prompt", None, None, None);
    usage.record(super::super::CompletedTurn {
        tenant: "first".into(),
        session: "same".into(),
        count: 1,
        provider: "openai".into(),
        usage: None,
    });
    let restored = UsageRecords::load(root);
    assert!(
        restored
            .snapshot(false)
            .iter()
            .all(|r| r.last_error.is_none())
    );
    let mut annotated = status(root, &restored).await;
    let first = annotated[0].last_error.as_ref().unwrap();
    let resolution = first.resolution.clone().unwrap();
    assert_eq!(first.message, "502: same");
    assert_eq!(first.at_unix_s, 42);
    assert_eq!(resolution.fix, "abc1234");
    assert!(resolution.at_unix_s > 42);
    assert!(
        annotated[1]
            .last_error
            .as_ref()
            .unwrap()
            .resolution
            .is_none()
    );
    let stored = fs::read_to_string(root.join(FILE)).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stored).unwrap(),
        json!({(id(0)): resolution})
    );
    let mut old = resolution.clone();
    old.fix = "stale".into();
    assert!(!change("first", Action::Reopen(old)).apply(root).unwrap());
    assert!(
        change("first", Action::Reopen(resolution))
            .apply(root)
            .unwrap()
    );
    annotate(root.into(), restored.projection.clone(), &mut annotated)
        .await
        .unwrap();
    assert!(
        annotated[0]
            .last_error
            .as_ref()
            .unwrap()
            .resolution
            .is_none()
    );
}

#[tokio::test]
async fn same_message_in_same_second_reopens_and_stale_actions_fail() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let update = example(root, "tenant");
    let id = update.occurrence_id.clone();
    let mut owner = UsageRecords::load(root);
    let mut stale = owner.snapshot(true);
    let first = stale[0].last_error.clone().unwrap();
    assert!(update.apply(root).unwrap());
    owner.served_error("tenant", "same", "502 Bad Gateway", "provider failed");
    let mut rows = owner.snapshot(true);
    rows[0].last_error.as_mut().unwrap().at_unix_s = first.at_unix_s;
    annotate(root.into(), owner.projection.clone(), &mut rows)
        .await
        .unwrap();
    annotate(root.into(), owner.projection.clone(), &mut stale)
        .await
        .unwrap();
    let new = rows[0].last_error.as_ref().unwrap();
    let fresh = stale[0].last_error.as_ref().unwrap();
    assert_eq!(fresh.occurrence_id, new.occurrence_id);
    assert!(fresh.resolution.is_none());
    assert_ne!(new.occurrence_id, id);
    assert_eq!(new.message, first.message);
    assert!(new.resolution.is_none());
    assert!(
        !Update {
            tenant_id: "tenant".into(),
            session_id: "same".into(),
            occurrence_id: id,
            action: Action::Resolve("old fix".into())
        }
        .apply(root)
        .unwrap()
    );
}

#[test]
fn independent_writers_preserve_each_other() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let changes: Vec<_> = (0..8)
        .map(|i| example(root, &format!("tenant{i}")))
        .collect();
    std::thread::scope(|scope| {
        for change in changes {
            scope.spawn(move || assert!(change.apply(root).unwrap()));
        }
    });
    assert_eq!(load(root).unwrap().len(), 8);
}

#[tokio::test]
async fn invalid_or_unavailable_storage_never_means_open_or_erases_other_fixes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let update = example(root, "tenant");
    for bad in [
        "",
        " ",
        "a\nb",
        "\x1b[31m",
        "x\u{202e}y",
        "sk-0123456789abcdefghijklmnop",
        &"x".repeat(161),
    ] {
        assert!(!valid_fix(bad), "{bad:?}");
    }
    assert!(valid_fix("123abc4: fixed 界"));
    fs::write(root.join(FILE), b"{").unwrap();
    let rows = status(root, &UsageRecords::load(root)).await;
    assert!(
        rows[0]
            .last_error
            .as_ref()
            .unwrap()
            .occurrence_id
            .is_empty()
    );
    assert!(update.apply(root).is_err());
    assert_eq!(fs::read(root.join(FILE)).unwrap(), b"{");
}
