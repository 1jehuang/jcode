use super::*;

#[test]
fn heavily_used_weak_match_never_outranks_cold_strong_match() {
    // Root entries avoid directory matches. Even maximal frecency must not
    // lift a filename-substring match above a cold filename-prefix match.
    let index = build_test_index(&["notes.txt", "anotes.txt"]);
    let mut frecency = empty_frecency();
    frecency
        .data
        .insert("anotes.txt".to_string(), (9_999, Frecency::now_secs()));

    let results = search_in_index("notes", &index, &frecency, limits(10));
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].path.as_ref(), "notes.txt");
    assert_eq!(results[1].path.as_ref(), "anotes.txt");
    assert!(results[0].score > results[1].score);
}

#[test]
fn frecency_bonus_reorders_only_within_a_tier() {
    // The bounded bonus breaks ties without disturbing tier order.
    let index = build_test_index(&["a/batch.rs", "other/batch.rs"]);
    let mut frecency = empty_frecency();
    frecency
        .data
        .insert("other/batch.rs".to_string(), (3, Frecency::now_secs()));

    let results = search_in_index("batch.rs", &index, &frecency, limits(10));
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].path.as_ref(), "other/batch.rs");
    assert_eq!(results[1].path.as_ref(), "a/batch.rs");
}

#[test]
fn recent_selection_frequency_breaks_equal_match_ties() {
    let index = build_test_index(&["a/lib.rs", "z/lib.rs"]);
    let mut frecency = empty_frecency();
    let now = Frecency::now_secs();
    frecency.data.insert("a/lib.rs".into(), (1, now));
    frecency.data.insert("z/lib.rs".into(), (100, now));

    let results = search_in_index("lib.rs", &index, &frecency, limits(10));
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].path.as_ref(), "z/lib.rs");
    assert_eq!(results[1].path.as_ref(), "a/lib.rs");
    assert!(results[0].score > results[1].score);
}

// -- Frecency::compact / recent_paths ----------------------------------

/// compact() must still enforce the memory cap when the log lock cannot be
/// acquired (read-only state dir): the merge and rewrite are skipped, but the
/// local map is trimmed so later selections cannot grow it without a limit
/// (greptile "ranking history loses its limit").
#[test]
fn frecency_compact_trims_local_map_when_lock_unavailable() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file_frecency.jsonl");

    let mut frecency = Frecency {
        data: HashMap::new(),
        file: Some(file.clone()),
        cwd: PathBuf::from("."),
    };
    // Overfill past the cap the way record() would (it compacts at 2x cap,
    // so a map above 1x cap is a realistic compact trigger).
    let over_cap = MAX_FRECENCY_ENTRIES + 5;
    for i in 0..over_cap {
        let key = format!("src/file_{i}.rs");
        frecency.data.insert(key, (1, Frecency::now_secs()));
    }

    // Make acquiring the lock fail: the lock file path is a directory,
    // so OpenOptions::open on it returns an error and with_log_lock bails.
    std::fs::create_dir_all(file.with_extension("lock")).unwrap();
    // The log itself stays readable, matching the finding: load succeeds,
    // only the lock fails.
    std::fs::write(&file, "").unwrap();

    frecency.compact();

    assert_eq!(
        frecency.data.len(),
        MAX_FRECENCY_ENTRIES,
        "compact must trim the local map even when the log lock is unavailable"
    );
}

#[test]
fn frecency_compact_trims_to_cap() {
    let mut frecency = empty_frecency();
    // Insert more than the cap, with monotonically increasing last_open so
    // the surviving set is deterministic (most recent entries kept).
    for i in 0..(MAX_FRECENCY_ENTRIES + 500) as u64 {
        frecency.data.insert(format!("file_{i}.rs"), (1, i));
    }
    assert_eq!(
        frecency.data.len(),
        MAX_FRECENCY_ENTRIES + 500,
        "precondition: all entries inserted"
    );

    frecency.compact();

    assert_eq!(frecency.data.len(), MAX_FRECENCY_ENTRIES);
    // last_open 0..500 are the oldest → dropped; 500..1500 survive.
    assert!(!frecency.data.contains_key("file_499.rs"));
    assert!(frecency.data.contains_key("file_500.rs"));
    assert!(frecency.data.contains_key("file_1499.rs"));
}

/// compact() must not double-count: the in-memory map already includes
/// the running totals this instance wrote to the shared log, so merging
/// the file back in has to keep the larger count per path, not sum
/// (PR 1889 review, "cleanup inflates saved counts").
#[test]
fn frecency_compact_does_not_double_count_own_records() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file_frecency.jsonl");

    let mut frecency = Frecency {
        data: HashMap::new(),
        file: Some(file.clone()),
        cwd: PathBuf::from("."),
    };
    // Same instance records the file three times: in-memory count is 3
    // and the log's last line for this path also says 3.
    frecency.record("src/main.rs");
    frecency.record("src/main.rs");
    frecency.record("src/main.rs");

    frecency.compact();

    let Some(&(freq, _)) = frecency.data.get("src/main.rs") else {
        panic!("entry must survive compact");
    };
    assert_eq!(
        freq, 3,
        "compact must keep the running total, not add the file copy on top"
    );

    // A reloaded instance sees the same total after the compact rewrite.
    let mut reloaded = Frecency {
        data: HashMap::new(),
        file: Some(file),
        cwd: PathBuf::from("."),
    };
    reloaded.load();
    let Some(&(freq, _)) = reloaded.data.get("src/main.rs") else {
        panic!("entry must survive reload");
    };
    assert_eq!(freq, 3, "the rewritten log must keep the running total");
}

/// Two terminals with in-memory maps loaded before either wrote must still
/// accumulate: each `record` re-reads the shared log under the lock before
/// incrementing, so the second append builds on the first (greptile
/// "terminals lose saved selections").
#[test]
fn frecency_record_merges_shared_log_before_incrementing() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file_frecency.jsonl");

    let terminal = || Frecency {
        data: HashMap::new(),
        file: Some(file.clone()),
        cwd: PathBuf::from("."),
    };
    let mut a = terminal();
    let mut b = terminal();
    a.load();
    b.load();

    a.record("src/main.rs");
    b.record("src/main.rs");

    let mut loaded = terminal();
    loaded.load();
    let Some(&(freq, _)) = loaded.data.get("src/main.rs") else {
        panic!("entry must survive reload");
    };
    assert_eq!(
        freq, 2,
        "two terminals recording from zero must accumulate to two, got {freq}"
    );
}

/// compact() runs under the same lock as record(): an append another
/// terminal made between our load and our compact must survive the rewrite
/// instead of being dropped by a stale snapshot (greptile
/// "terminals lose saved selections").
#[test]
fn frecency_compact_keeps_another_terminal_intervening_append() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("file_frecency.jsonl");

    let mut stale = Frecency {
        data: HashMap::new(),
        file: Some(file.clone()),
        cwd: PathBuf::from("."),
    };
    stale.record("src/main.rs");

    // Another terminal (fresh instance, own load) appends while `stale`'s
    // in-memory map predates the append.
    let mut other = Frecency {
        data: HashMap::new(),
        file: Some(file.clone()),
        cwd: PathBuf::from("."),
    };
    other.record("src/other.rs");

    stale.compact();

    let mut reloaded = Frecency {
        data: HashMap::new(),
        file: Some(file),
        cwd: PathBuf::from("."),
    };
    reloaded.load();
    assert!(
        reloaded.data.contains_key("src/other.rs"),
        "compact must not drop another terminal's intervening append"
    );
    assert!(reloaded.data.contains_key("src/main.rs"));
}

#[test]
fn frecency_recent_paths_returns_recorded_paths_in_score_order() {
    let mut frecency = empty_frecency();
    frecency.record("src/main.rs");
    frecency.record("Cargo.toml");
    frecency.record("src/main.rs"); // second open → higher frequency

    let recent = frecency.recent_paths();
    assert_eq!(recent.len(), 2);
    // src/main.rs was opened twice → higher score → ranks first.
    assert_eq!(recent[0], "src/main.rs");
    assert_eq!(recent[1], "Cargo.toml");
}
