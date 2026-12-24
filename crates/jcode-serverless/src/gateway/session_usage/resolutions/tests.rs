use super::super::UsageRecords;
use super::*;
use serde_json::json;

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
    let mut annotated = restored.snapshot(true);
    annotate(root.into(), &mut annotated).await.unwrap();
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
    annotate(root.into(), &mut annotated).await.unwrap();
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
    annotate(root.into(), &mut rows).await.unwrap();
    annotate(root.into(), &mut stale).await.unwrap();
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
    let mut rows = UsageRecords::load(root).snapshot(true);
    annotate(root.into(), &mut rows).await.unwrap();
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
