use super::*;
use crate::{SecretString, TenantId};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

fn tenant(base: &Path, name: &str) -> Result<TenantContext> {
    TenantContext::remote(
        TenantId::remote(name)?,
        base,
        "unused",
        SecretString::new("fixture"),
    )
}

const RECORD: &[u8] = br#"{"turns":[{"prompt":"question","response":"reply"}]}"#;

#[test]
fn only_the_bound_native_execution_can_observe_the_account() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = tenant(root.path(), "team")?;
    let local = TenantContext::local(ctx.store().root().to_owned());
    assert!(HostedSessionSearch::bind(&local, "chat").is_err());
    for id in [
        "",
        "../chat",
        "team::chat",
        "mobile::chat",
        "chat.checkpoint",
    ] {
        assert!(HostedSessionSearch::bind(&ctx, id).is_err());
    }
    let search = HostedSessionSearch::bind(&ctx, "chat")?;
    let empty = |_| panic!("unexpected record");
    assert!(!search.scan("team::chat", false, 1, empty)?);
    assert!(!ctx.store().root().exists());
    ctx.store().write_scoped("sessions/chat.json", RECORD)?;
    for caller in [
        "chat",
        "team2::chat",
        "team::other",
        "team::mobile::chat",
        "gateway-swarm:::chat",
    ] {
        assert!(
            search
                .clone()
                .scan(caller, true, usize::MAX, empty)
                .is_err()
        );
    }
    assert!(!search.scan("team::chat", false, 1, empty)?);
    let mut ids = Vec::new();
    assert!(!search.scan("team::chat", true, 1, |t| ids.push(t.id))?);
    assert_eq!(ids, ["chat"]);
    Ok(())
}

#[test]
fn project_only_visible_completed_turns_not_checkpoints_receipts_or_labels() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = tenant(root.path(), "team")?;
    let store = ctx.store();
    let search = HostedSessionSearch::bind(&ctx, "chat")?;
    for name in [
        "chat.checkpoint.json",
        "x.journal.json",
        "ignored.jsonl",
        "invalid:id.json",
    ] {
        store.write_scoped(format!("sessions/{name}"), RECORD)?;
    }
    for (name, data) in [
        ("broken", "{"),
        ("array", r#"[[{"prompt":"hidden","response":"hidden"}]]"#),
        ("local", r#"{"messages":[],"id":"other"}"#),
        (
            "mismatch",
            r#"{"turns":[{"prompt":"x","response":"y"}],"tenant_id":"other"}"#,
        ),
        (
            "wrongid",
            r#"{"turns":[{"prompt":"x","response":"y"}],"session_id":"chat"}"#,
        ),
    ] {
        store.write_scoped(format!("sessions/{name}.json"), data.as_bytes())?;
    }
    store.write_scoped(
        "sessions/mine.json",
        br#"{
        "context":{"system":"hidden","history":["hidden"]},"relay_history":["hidden"],
        "last_served_account":"hidden","last_served_model":"not a valid model",
        "turns":[{"prompt":"question <system-reminder>hidden","response":"answer"}]
    }"#,
    )?;
    let mut ids = Vec::new();
    assert!(!search.scan("team::chat", false, usize::MAX, |record| {
        ids.push(record.id);
        assert_eq!(record.model, None);
        assert_eq!(
            record.messages,
            [
                (Role::User, "question".into()),
                (Role::Assistant, "answer".into())
            ]
        );
    })?);
    assert_eq!(ids, ["mine"]);
    Ok(())
}

#[test]
fn directory_and_leaf_links_never_supply_names_or_contents_even_after_enumeration() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = tenant(root.path(), "team")?;
    let peer = tenant(root.path(), "peer")?;
    let other = peer.store().write_scoped("sessions/same.json", RECORD)?;
    let search = HostedSessionSearch::bind(&ctx, "chat")?;
    let dir = ctx.store().sessions_dir();
    fs::create_dir(ctx.store().root())?;
    symlink(peer.store().sessions_dir(), &dir)?;
    let err = search
        .scan("team::chat", true, usize::MAX, |_| panic!())
        .unwrap_err();
    assert_eq!(err.to_string(), "hosted session storage unavailable");
    fs::remove_file(&dir)?;
    fs::create_dir(&dir)?;
    symlink(&other, dir.join("linked.json"))?;
    fs::hard_link(&other, dir.join("shared.json"))?;
    let later = ctx.store().write_scoped("sessions/older.json", RECORD)?;
    fs::File::open(&later)?.set_modified(SystemTime::UNIX_EPOCH)?;
    ctx.store().write_scoped("sessions/first.json", RECORD)?;
    let mut ids = Vec::new();
    assert!(!search.scan("team::chat", true, 2, |record| {
        ids.push(record.id);
        fs::remove_file(&later).unwrap();
        symlink(&other, &later).unwrap();
    })?);
    assert_eq!(ids, ["first"]);
    Ok(())
}

#[test]
fn apply_limits_after_current_exclusion_and_bound_exhaustive_reads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = tenant(root.path(), "team")?;
    let search = HostedSessionSearch::bind(&ctx, "chat")?;
    for (index, name) in ["old", "recent", "chat"].iter().enumerate() {
        let path = ctx
            .store()
            .write_scoped(format!("sessions/{name}.json"), RECORD)?;
        fs::File::open(path)?
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(index as u64))?;
    }
    let mut ids = Vec::new();
    assert!(search.scan("team::chat", false, 1, |record| ids.push(record.id))?);
    assert_eq!(ids, ["recent"]);
    ctx.store()
        .scoped_lock_file("sessions/large.json")?
        .set_len(100 * 1024 * 1024)?;
    ids.clear();
    assert!(search.scan("team::chat", false, usize::MAX, |record| {
        ids.push(record.id)
    })?);
    assert_eq!(ids, ["recent", "old"]);
    Ok(())
}

#[test]
fn oversized_turn_arrays_are_bounded_even_with_small_messages() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = tenant(root.path(), "team")?;
    let search = HostedSessionSearch::bind(&ctx, "chat")?;
    let save = |turns| {
        ctx.store().replace_scoped(
            "sessions/past.json",
            &serde_json::to_vec(&serde_json::json!({"turns":turns}))?,
        )
    };
    save(vec![
        serde_json::json!({"prompt":"x".repeat(4 * 1024 * 1024), "response":""}),
    ])?;
    assert!(search.scan("team::chat", false, usize::MAX, |_| panic!())?);
    save(
        (0..4097)
            .map(|i| serde_json::json!({"prompt":i.to_string(),"response":""}))
            .collect::<Vec<_>>(),
    )?;
    let mut found = Vec::new();
    assert!(search.scan("team::chat", false, usize::MAX, |t| found = t.messages)?);
    assert_eq!(found.len(), 4096);
    assert_eq!(found[0].1, "1");
    assert_eq!(found[4095].1, "4096");
    Ok(())
}
