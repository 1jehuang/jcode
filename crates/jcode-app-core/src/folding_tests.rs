use super::*;

fn tmp_ledger(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("jcode-folding-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn rep_line(count: usize) -> String {
    "WARN connection refused on port 5432, retrying\n".repeat(count)
}

#[test]
fn consecutive_runs_fold_with_count() {
    let text = rep_line(100);
    assert!(text.chars().count() >= MIN_OUTPUT_CHARS);
    let folded = fold_identical_runs(&text);
    assert_eq!(
        folded,
        "WARN connection refused on port 5432, retrying (x 100)\n"
    );
}

#[test]
fn json_array_30_items_samples() {
    let arr: Vec<i32> = (0..30).collect();
    let text = serde_json::to_string(&arr).unwrap();
    let sampled = sample_json_array(&text).expect("30-item array should sample");
    let value: serde_json::Value = serde_json::from_str(&sampled).unwrap();
    let items = value.as_array().unwrap();
    assert_eq!(value[0], serde_json::json!(0));
    let marker = items.last().unwrap();
    assert_eq!(marker["original_count"], serde_json::json!(30));
    assert_eq!(
        marker["showing"],
        serde_json::json!(format!("showing {} of 30 items", items.len() - 1))
    );
    assert!(marker["note"].as_str().unwrap().ends_with("items folded"));
}

#[test]
fn json_array_29_items_does_not_sample() {
    let arr: Vec<i32> = (0..29).collect();
    let text = serde_json::to_string(&arr).unwrap();
    assert!(sample_json_array(&text).is_none());
}

#[test]
fn outlier_row_is_kept() {
    let mut rows: Vec<serde_json::Value> = (0..50)
        .map(|i| serde_json::json!({ "latency_ms": 100 + i % 3, "id": i }))
        .collect();
    rows[42]["latency_ms"] = serde_json::json!(90000);
    let text = serde_json::to_string(&rows).unwrap();
    let sampled = sample_json_array(&text).expect("array should sample");
    assert!(sampled.contains("90000"), "outlier row must be kept");
    let value: serde_json::Value = serde_json::from_str(&sampled).unwrap();
    assert!(value.as_array().unwrap().len() > JSON_ARRAY_KEEP);
}

#[test]
fn error_row_is_kept() {
    let rows: Vec<serde_json::Value> = (0..40)
        .map(|i| {
            if i == 33 {
                serde_json::json!({ "status": "failed", "id": i })
            } else {
                serde_json::json!({ "status": "ok", "id": i })
            }
        })
        .collect();
    let text = serde_json::to_string(&rows).unwrap();
    let sampled = sample_json_array(&text).expect("array should sample");
    assert!(sampled.contains("failed"), "error row must be kept");
}

#[test]
fn ansi_and_progress_lines_stripped() {
    let text = "\u{1b}[32mok\u{1b}[0m\nstep1\rstep2\rdone";
    assert_eq!(strip_ansi_and_progress(text), "ok\ndone\n");
}

#[test]
fn crlf_lines_share_the_cleanup_and_repetition_pipeline() {
    // CRLF lines must run the same ANSI stripping as LF lines, not return
    // early with their escapes intact.
    let ansi_crlf = "\u{1b}[32mok\u{1b}[0m\r\n";
    assert_eq!(strip_ansi_and_progress(ansi_crlf), "ok\n\n");
    // The \r terminator must not survive inside folded lines: a run of
    // identical CRLF lines folds with a space before the count, not a
    // carriage return.
    let run: String = "WARN lost connection\r\n".repeat(100);
    assert!(run.chars().count() >= MIN_OUTPUT_CHARS);
    let cleaned = strip_ansi_and_progress(&run);
    let folded = fold_identical_runs(&cleaned);
    assert_eq!(folded, "WARN lost connection (x 100)\n\n");
    assert!(!folded.contains('\r'));
}

#[test]
fn identical_output_folds_for_each_session_that_produced_it() {
    // Content addressing gives both sessions the same ref; each must be
    // recorded as an owner, or the second session's fold_expand fails.
    let dir = tmp_ledger("multi-owner");
    let text = rep_line(120);
    let first = fold_with_ledger(&dir, "session-a", "bash", &text, false);
    assert!(first.folded);
    let second = fold_with_ledger(&dir, "session-b", "bash", &text, false);
    assert!(second.folded);
    assert_eq!(first.ref_id, second.ref_id);
    let ref_id = second.ref_id.unwrap();
    assert!(owned_by(&dir, &ref_id, "session-a"));
    assert!(owned_by(&dir, &ref_id, "session-b"));
    assert_eq!(expand_ref_in(&dir, &ref_id).as_deref(), Some(text.as_str()));
    // A session that never produced the content stays locked out.
    assert!(!owned_by(&dir, &ref_id, "session-c"));
}

#[cfg(unix)]
#[test]
fn ownership_write_failure_fails_the_fold() {
    // A ref the session cannot expand is worse than no fold: record_owner
    // failing must abort the fold instead of shipping a dead citation.
    // Root ignores directory write bits, so the setup below cannot block.
    if jcode_sys::geteuid() == 0 {
        return;
    }
    let dir = tmp_ledger("owner-write-fail");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::create_dir(&dir).unwrap();
    // Pre-create the index and lock file while the dir is writable, then
    // make the directory read-only: any new temp file write fails.
    let text = rep_line(120);
    assert!(fold_with_ledger(&dir, "session-a", "bash", &text, false).folded);
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    let folded = fold_with_ledger(&dir, "session-b", "bash", &text, false);
    assert!(!folded.folded, "failed ownership write must fail the fold");
    assert_eq!(folded.text, text);
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn concurrent_owner_records_do_not_lose_each_other() {
    // Interleaved load-modify-save cycles must not drop grants: the
    // writers' lock turns each record into a read of the latest state.
    let dir = tmp_ledger("owner-races");
    let handles: Vec<_> = ["a", "b", "c", "d"]
        .iter()
        .map(|session| {
            let dir = dir.clone();
            let session = session.to_string();
            std::thread::spawn(move || {
                for _ in 0..20 {
                    let _ = record_owner(&dir, "ref-a", &session);
                    let _ = record_owner(&dir, "ref-b", &session);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let owners = load_owners(&dir);
    for key in ["ref-a", "ref-b"] {
        let recorded = owners.get(key).unwrap();
        for session in ["a", "b", "c", "d"] {
            assert!(recorded.contains(session), "{key} lost session {session}");
        }
    }
}

#[test]
fn prune_drops_ownership_entries_with_their_originals() {
    let dir = tmp_ledger("owner-prune");
    let big = "x\n".repeat(2000);
    let small = "y\n".repeat(500);
    let old = store_original(&dir, &big).unwrap();
    let kept = store_original(&dir, &small).unwrap();
    assert!(record_owner(&dir, &old, "session-a"));
    assert!(record_owner(&dir, &kept, "session-b"));
    let total = (big.len() + small.len()) as u64;
    let pruned = prune_ledger_with_budget(&dir, total - 1, small.len() as u64, None);
    assert_eq!(pruned, vec![old.clone()]);
    assert!(
        !owned_by(&dir, &old, "session-a"),
        "pruned ref loses its grant"
    );
    assert!(
        owned_by(&dir, &kept, "session-b"),
        "kept ref keeps its grant"
    );
    assert!(
        dir.join(owners_file_name()).exists(),
        "index itself survives"
    );
}

#[test]
fn owners_write_leaves_no_temp_files() {
    let dir = tmp_ledger("owners-temp");
    let text = rep_line(120);
    assert!(fold_with_ledger(&dir, "session-a", "bash", &text, false).folded);
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-owners-"))
        .collect();
    assert!(leftovers.is_empty(), "no owners temp files may linger");
}

#[test]
fn error_output_never_folded() {
    let dir = tmp_ledger("error-bypass");
    let text = rep_line(100);
    let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, true);
    assert!(!folded.folded);
    assert_eq!(folded.text, text);
}

#[test]
fn small_output_bypassed() {
    let dir = tmp_ledger("small-bypass");
    let folded = fold_with_ledger(&dir, "test-owner", "bash", "short", false);
    assert!(!folded.folded);
    assert_eq!(folded.text, "short");
}

#[test]
fn high_entropy_output_not_folded() {
    let dir = tmp_ledger("threshold");
    let mut text = String::new();
    for i in 0..100 {
        text.push_str(&format!("unique diagnostic payload line number {i} here\n"));
    }
    let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
    assert!(!folded.folded);
    assert_eq!(folded.text, text);
}

#[test]
fn token_guard_rejects_bytes_only_win() {
    // A cleaned text of 4-byte chars folds to fewer bytes but more
    // chars, so the chars/4 estimate can grow while bytes shrink.
    let cleaned = "\u{1F600}".repeat(20);
    let reduced = "b".repeat(45);
    assert!((reduced.len() as f64) < (cleaned.len() as f64) * MAX_FOLD_RATIO);
    assert!(est_tokens(&reduced) >= est_tokens(&cleaned));
    assert!(!should_ship(&cleaned, &reduced));
    let cleaned = "a".repeat(100);
    assert!(should_ship(&cleaned, &"b".repeat(50)));
}

#[test]
fn secret_shaped_output_not_folded_and_not_ledgered() {
    let dir = tmp_ledger("secrets");
    let mut text = rep_line(50);
    text.push_str("DB_PASSWORD=supersecretpw123\n");
    text.push_str("\"api_key\": \"abcdefgh12345678\"\n");
    text.push_str("auth_token=zzzzzzzzzzzzzzz\n");
    let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
    assert!(!folded.folded);
    assert_eq!(folded.text, text);
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
}

#[test]
fn ledger_round_trip() {
    let dir = tmp_ledger("round-trip");
    let text = rep_line(100);
    let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
    assert!(folded.folded, "should fold: {}", folded.text);
    let ref_id = folded.ref_id.expect("folded output carries a ref");
    assert!(folded.text.contains(&format!(
        "[folded {ref_id} (original {} bytes). Use the fold_expand tool with ref {ref_id} \
         to recover the full output.]",
        text.len()
    )));
    assert_eq!(expand_ref_in(&dir, &ref_id).as_deref(), Some(text.as_str()));
}

#[test]
fn expand_ref_rejects_malformed_refs() {
    let dir = tmp_ledger("malformed");
    assert!(expand_ref_in(&dir, "nope").is_none());
    assert!(expand_ref_in(&dir, "zzzzzzzzzzzzzzzz-12.txt").is_none());
    assert!(expand_ref_in(&dir, "../config.toml").is_none());
    assert!(expand_ref_in(&dir, "0123456789abcdef-12.sh").is_none());
}

#[test]
fn same_input_yields_same_ref_id() {
    let dir = tmp_ledger("determinism");
    let text = rep_line(120);
    let first = store_original(&dir, &text).unwrap();
    let second = store_original(&dir, &text).unwrap();
    assert_eq!(first, second);
}

#[test]
fn expand_caps_oversized_content() {
    let dir = tmp_ledger("cap");
    let big = "a".repeat(EXPAND_CAP_BYTES + 100);
    let ref_id = store_original(&dir, &big).unwrap();
    let expanded = expand_ref_in(&dir, &ref_id).unwrap();
    assert!(expanded.len() > EXPAND_CAP_BYTES);
    assert!(expanded.contains("truncated at"));
}

#[test]
fn prune_removes_oldest_entries_past_trigger() {
    let dir = tmp_ledger("prune");
    let big = "x\n".repeat(2000);
    let small = "y\n".repeat(500);
    let first = store_original(&dir, &big).unwrap();
    let second = store_original(&dir, &small).unwrap();
    // Backdate the big entry so prune drops it first.
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let file = std::fs::File::options()
        .write(true)
        .open(dir.join(&first))
        .unwrap();
    file.set_modified(old_time).unwrap();
    drop(file);
    // Trigger just under the current total, target that keeps the small
    // entry once the big one is gone.
    let total = (big.len() + small.len()) as u64;
    prune_ledger_with_budget(&dir, total - 1, small.len() as u64, None);
    assert!(!dir.join(&first).exists(), "oldest entry must be pruned");
    assert!(dir.join(&second).exists(), "newest entry must survive");
    // Under the trigger nothing is touched.
    prune_ledger_with_budget(&dir, total * 10, 0, None);
    assert!(dir.join(&second).exists());
}

#[test]
fn prune_never_removes_the_just_stored_ref() {
    let dir = tmp_ledger("prune-keep");
    let big = "x\n".repeat(2000);
    let small = "y\n".repeat(500);
    let old = store_original(&dir, &big).unwrap();
    let kept = store_original(&dir, &small).unwrap();
    // Backdate the just-stored ref: without the keep exemption prune
    // would drop the very ref this store is about to hand out.
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let file = std::fs::File::options()
        .write(true)
        .open(dir.join(&kept))
        .unwrap();
    file.set_modified(old_time).unwrap();
    drop(file);
    let total = (big.len() + small.len()) as u64;
    prune_ledger_with_budget(&dir, total - 1, 0, Some(&kept));
    assert!(
        dir.join(&kept).exists(),
        "just-stored ref must survive prune"
    );
    assert!(!dir.join(&old).exists(), "older entry pruned instead");
}

#[test]
fn store_leaves_no_partial_entries_visible() {
    // store_original renames into place, so the ledger only ever holds
    // complete entries and no .tmp- leftovers on success.
    let dir = tmp_ledger("atomic-store");
    let text = rep_line(120);
    let ref_id = store_original(&dir, &text).unwrap();
    assert_eq!(expand_ref_in(&dir, &ref_id).as_deref(), Some(text.as_str()));
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "no temp files may linger");
}

#[test]
fn store_is_idempotent_for_existing_entry() {
    let dir = tmp_ledger("idempotent");
    let text = rep_line(120);
    let first = store_original(&dir, &text).unwrap();
    std::fs::write(dir.join(&first), "tampered").unwrap();
    let second = store_original(&dir, &text).unwrap();
    assert_eq!(first, second);
    assert_eq!(
        std::fs::read_to_string(dir.join(&first)).unwrap(),
        "tampered",
        "existing ledger entries are never rewritten"
    );
}

#[test]
fn valid_ref_id_shapes() {
    assert!(valid_ref_id("0123456789abcdef-12.txt"));
    assert!(!valid_ref_id("0123456789abcdef-12"), "missing ext");
    assert!(!valid_ref_id("0123456789abcdefg-12.txt"), "hash too long");
    assert!(!valid_ref_id("0123456789abcde-12.txt"), "hash too short");
    assert!(!valid_ref_id("0123456789abcdez-12.txt"), "non-hex hash");
    assert!(!valid_ref_id("0123456789abcdef-.txt"), "empty length");
    assert!(!valid_ref_id("-12.txt"), "empty hash");
    assert!(!valid_ref_id("0123456789abcdef-1x.txt"), "non-digit len");
    assert!(!valid_ref_id("0123456789abcdef-12.tx"), "wrong ext");
}

#[test]
fn error_shape_status_and_value_kinds() {
    let status_row = serde_json::json!({ "status": "failed" });
    assert!(row_has_error_shape(&status_row));
    let ok_row = serde_json::json!({ "status": "ok" });
    assert!(!row_has_error_shape(&ok_row));
    let success_num = serde_json::json!({ "status": 200 });
    assert!(!row_has_error_shape(&success_num));
    let null_err = serde_json::json!({ "error": null });
    assert!(!row_has_error_shape(&null_err));
    let empty_err = serde_json::json!({ "error": "" });
    assert!(!row_has_error_shape(&empty_err));
    let bool_failed = serde_json::json!({ "failed": true });
    assert!(row_has_error_shape(&bool_failed));
    let bool_not_failed = serde_json::json!({ "failed": false });
    assert!(!row_has_error_shape(&bool_not_failed));
    let obj_failed = serde_json::json!({ "failed": { "code": 1 } });
    assert!(row_has_error_shape(&obj_failed));
    let not_obj = serde_json::json!(5);
    assert!(!row_has_error_shape(&not_obj));
    let no_keys = serde_json::json!({});
    assert!(!row_has_error_shape(&no_keys));
    // Status-like strings that clearly indicate failure must qualify even
    // when they do not contain the literal words the guard checks.
    let err_status = serde_json::json!({ "status": "error" });
    assert!(row_has_error_shape(&err_status));
    let busy_status = serde_json::json!({ "status": "busy" });
    assert!(row_has_error_shape(&busy_status));
    let code_status = serde_json::json!({ "status": "429" });
    assert!(row_has_error_shape(&code_status));
    // The success guard is a substring check: "healthy" contains none of
    // ok/success/200, so it counts as error-shaped and the sampler keeps
    // the row. Conservative by design: a kept extra row costs nothing, a
    // dropped error row could hide the only failure.
    let healthy_status = serde_json::json!({ "status": "healthy" });
    assert!(row_has_error_shape(&healthy_status));
}

#[test]
fn numeric_outlier_skips_non_numeric_and_sparse_fields() {
    let rows: Vec<serde_json::Value> = (0..30)
        .map(|i| serde_json::json!({ "name": format!("row-{i}") }))
        .collect();
    // No numeric fields at all: no outlier detection applies.
    assert!(!row_is_numeric_outlier(
        &rows[0],
        &numeric_field_stats(&rows)
    ));
    let mixed: Vec<serde_json::Value> = (0..30)
        .map(|i| serde_json::json!({ "v": i, "rare": if i < 5 { 1 } else { 0 } }))
        .collect();
    // `rare` is zero for most rows, so its MAD is 0. A constant field
    // cannot be judged by spread, so any row that differs from the median
    // is kept rather than folded away: the exception is the signal.
    assert!(row_is_numeric_outlier(
        &mixed[0],
        &numeric_field_stats(&mixed)
    ));
    assert!(!row_is_numeric_outlier(
        &mixed[29],
        &numeric_field_stats(&mixed)
    ));
    let non_obj_rows: Vec<serde_json::Value> = (0..30).map(|i| serde_json::json!(i)).collect();
    assert!(!row_is_numeric_outlier(
        &non_obj_rows[0],
        &numeric_field_stats(&non_obj_rows)
    ));
}

#[test]
fn fold_identical_runs_handles_short_runs_and_tail_newlines() {
    assert_eq!(fold_identical_runs("a\nb\nc"), "a\nb\nc");
    assert_eq!(fold_identical_runs("a\na"), "a\na", "2-run stays");
    assert_eq!(fold_identical_runs("x\nx\nx"), "x (x 3)");
    assert_eq!(
        fold_identical_runs("\n\n\n"),
        "\n\n\n",
        "empty lines never fold"
    );
}

#[cfg(unix)]
#[test]
fn fold_with_ledger_returns_original_on_write_failure() {
    // Root ignores directory write bits, so the setup below cannot block.
    if jcode_sys::geteuid() == 0 {
        return;
    }
    // A read-only ledger dir makes store_original fail; fold must pass the
    // original through untouched.
    let dir = tmp_ledger("write-fail");
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::create_dir(&dir).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    let text = rep_line(100);
    let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
    assert!(!folded.folded);
    assert_eq!(folded.text, text);
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn json_pipeline_folds_array_and_marks_count() {
    let dir = tmp_ledger("json-pipeline");
    let rows: Vec<serde_json::Value> = (0..100)
        .map(|i| {
            serde_json::json!({ "id": i, "name": format!("service-endpoint-row-{i}"), "latency_ms": 100 })
        })
        .collect();
    let text = serde_json::to_string(&rows).unwrap();
    assert!(text.chars().count() >= MIN_OUTPUT_CHARS);
    let folded = fold_with_ledger(&dir, "test-owner", "bash", &text, false);
    assert!(folded.folded, "100 identical-shape rows must fold");
    assert!(folded.text.contains("showing "));
    assert!(folded.text.contains("\"original_count\":100"));
}

#[test]
fn prune_keeps_grants_for_restored_originals() {
    // Between remove_file and the owners update, another session can
    // re-store the same content (same content address) and record its
    // grant. The prune must not drop that fresh grant while the
    // original is back on disk.
    let dir = tmp_ledger("prune-race");
    let text = rep_line(120);
    let ref_a = store_original(&dir, &text).unwrap();
    assert!(record_owner(&dir, &ref_a, "session-a"));
    // Simulate the race: the prune removed the file, then session-b
    // re-stored identical output and recorded its grant.
    std::fs::remove_file(dir.join(&ref_a)).unwrap();
    let ref_b = store_original(&dir, &text).unwrap();
    assert_eq!(ref_a, ref_b);
    assert!(record_owner(&dir, &ref_b, "session-b"));
    // The stale prune list now includes the ref that is back on disk.
    prune_owners(&dir, &[ref_b.clone()]);
    assert!(owned_by(&dir, &ref_b, "session-b"), "fresh grant survives");
    assert!(
        owned_by(&dir, &ref_b, "session-a"),
        "re-stored ref keeps all grants"
    );
    // A pruned ref that is truly gone still loses its grants.
    std::fs::remove_file(dir.join(&ref_b)).unwrap();
    prune_owners(&dir, &[ref_b.clone()]);
    assert!(!owned_by(&dir, &ref_b, "session-a"));
    assert!(!owned_by(&dir, &ref_b, "session-b"));
}

#[test]
fn prune_skips_subdirectories_and_survives_unreadable_ledger() {
    let dir = tmp_ledger("prune-mixed");
    // A subdirectory must be skipped by the prune walk (is_file gate).
    std::fs::create_dir_all(dir.join("nested")).unwrap();
    let text = rep_line(120);
    let _ref = store_original(&dir, &text).unwrap();
    // Subdirectory adds nothing to the byte total (is_file gate), so a
    // trigger just under the file total must prune the file.
    prune_ledger_with_budget(&dir, text.len() as u64 - 1, 0, None);
    assert!(dir.join("nested").exists(), "dirs never pruned");
    assert!(!dir.join(&_ref).exists(), "file pruned past trigger");

    // A path where read_dir fails (parent is a file) returns silently.
    let not_a_dir =
        std::env::temp_dir().join(format!("jcode-folding-notdir-{}", std::process::id()));
    std::fs::write(&not_a_dir, "x").unwrap();
    prune_ledger_with_budget(&not_a_dir, 0, 0, None);
    std::fs::remove_file(&not_a_dir).unwrap();
}

#[cfg(unix)]
#[test]
fn prune_skips_entries_it_cannot_remove() {
    // remove_file can fail (e.g. read-only ledger dir); prune must skip
    // the failed entry without panicking or miscounting. Root ignores
    // write bits, so the locking setup below cannot block there.
    if jcode_sys::geteuid() == 0 {
        return;
    }
    let dir = tmp_ledger("prune-locked");
    let text = rep_line(120);
    let _ref = store_original(&dir, &text).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    prune_ledger_with_budget(&dir, text.len() as u64 - 1, 0, None);
    assert!(dir.join(&_ref).exists(), "unremovable entry must survive");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn prune_skips_broken_symlinks_and_entries_without_mtime() {
    let dir = tmp_ledger("prune-symlink");
    // A dangling symlink fails entry.metadata(); prune must skip it. Also
    // a self-referential symlink (ELOOP) takes the same skip path.
    std::os::unix::fs::symlink("nowhere", dir.join("dangling.txt")).unwrap();
    let looped = dir.join("loop.txt");
    std::os::unix::fs::symlink("loop.txt", &looped).unwrap();
    let text = rep_line(120);
    let _ref = store_original(&dir, &text).unwrap();
    prune_ledger_with_budget(&dir, text.len() as u64 - 1, 0, None);
    assert!(
        dir.join("dangling.txt").symlink_metadata().is_ok(),
        "dangling symlink left alone"
    );
    assert!(looped.symlink_metadata().is_ok(), "loop symlink left alone");
    assert!(!dir.join(&_ref).exists(), "real file pruned");
}

#[test]
fn fold_tool_output_without_usable_home_returns_original() {
    let _env = crate::storage::lock_test_env();
    let previous = crate::env::var_os("JCODE_HOME");
    // Point JCODE_HOME at a path whose parent is a regular file, so
    // create_dir_all fails and ledger_dir() is None: fail-closed pass-through.
    let parent = std::env::temp_dir().join(format!("jcode-folding-block-{}", std::process::id()));
    std::fs::write(&parent, "x").unwrap();
    crate::env::set_var("JCODE_HOME", parent.join("home"));
    let text = rep_line(100);
    let folded = fold_tool_output("bash", &text, false);
    assert!(!folded.folded);
    assert_eq!(folded.text, text);
    std::fs::remove_file(&parent).unwrap();
    // Restore the inherited value instead of unconditionally removing it.
    match previous {
        Some(v) => crate::env::set_var("JCODE_HOME", v),
        None => crate::env::remove_var("JCODE_HOME"),
    }
}

#[test]
fn strip_ansi_handles_truncated_escape_at_end_of_input() {
    // A CSI sequence cut off by end-of-input must not loop or panic.
    assert_eq!(strip_ansi_and_progress("ok\u{1b}["), "ok\n");
    assert_eq!(strip_ansi_and_progress("x\u{1b}"), "x\n");
}

#[test]
fn strip_ansi_leaves_bare_escape_bytes_for_non_csi_sequences() {
    // Only ESC [ starts a CSI scan; a bare ESC consumes just the ESC
    // byte, so the following character (single-char escape like ESC M)
    // survives. OSC (ESC ] ... BEL) is likewise not CSI: the ESC is
    // dropped and the payload remains. Both cases must not panic, must
    // never leave an ESC byte behind, and keep everything else intact.
    assert_eq!(strip_ansi_and_progress("a\u{1b}M"), "aM\n");
    let osc = strip_ansi_and_progress("\u{1b}]0;title\u{7}ok");
    assert!(!osc.contains('\u{1b}'), "ESC must never survive: {osc:?}");
    assert!(osc.contains("ok"), "tail after OSC survives: {osc:?}");
}

#[test]
fn json_outlier_detection_ignores_non_numeric_fields() {
    let rows: Vec<serde_json::Value> = (0..30)
        .map(|i| {
            serde_json::json!({
                "id": i,
                "name": format!("endpoint-{i}"),
                "nested": { "deep": true }
            })
        })
        .collect();
    // `name` and `nested` are non-numeric and must be skipped; `id` is a
    // tight sequence, so no row is an outlier.
    assert!(!row_is_numeric_outlier(
        &rows[0],
        &numeric_field_stats(&rows)
    ));

    // A numeric field present in too few rows is too sparse to judge.
    let sparse: Vec<serde_json::Value> = (0..30)
        .map(|i| {
            let mut row = serde_json::json!({ "id": i });
            if i < 5 {
                row["extra"] = serde_json::json!(9_000_000);
            }
            row
        })
        .collect();
    assert!(!row_is_numeric_outlier(
        &sparse[0],
        &numeric_field_stats(&sparse)
    ));
}

#[test]
fn constant_numeric_field_keeps_its_single_stray_row() {
    // 30 rows share latency_ms = 100 except one at 90000. A constant field
    // has zero MAD, so the stray row must still be treated as an outlier
    // rather than folded away with the identical majority.
    let rows: Vec<serde_json::Value> = (0..30)
        .map(|i| {
            serde_json::json!({
                "latency_ms": if i == 12 { 90_000 } else { 100 }
            })
        })
        .collect();
    let stats = numeric_field_stats(&rows);
    assert!(
        row_is_numeric_outlier(&rows[12], &stats),
        "the one row that differs must not be folded"
    );
    assert!(
        !row_is_numeric_outlier(&rows[0], &stats),
        "the identical majority is not an outlier"
    );
}

#[test]
fn top_level_entry_points_use_jcode_home_ledger() {
    let _env = crate::storage::lock_test_env();
    struct HomeGuard {
        previous: Option<std::ffi::OsString>,
    }
    impl HomeGuard {
        fn new(path: &std::path::Path) -> Self {
            // Capture the inherited value BEFORE the first assignment so
            // the test restores the caller's environment instead of
            // masking it.
            let previous = crate::env::var_os("JCODE_HOME");
            crate::env::set_var("JCODE_HOME", path);
            Self { previous }
        }
    }
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                crate::env::set_var("JCODE_HOME", previous);
            } else {
                crate::env::remove_var("JCODE_HOME");
            }
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    // Exercise both guard branches: first with a previous value set
    // (restores it), then without (removes the var).
    {
        crate::env::set_var("JCODE_HOME", tmp.path());
        let _seeded = HomeGuard::new(tmp.path());
        let text = rep_line(100);
        assert!(fold_tool_output("bash", &text, false).folded);
    }
    crate::env::remove_var("JCODE_HOME");
    let _guard = HomeGuard::new(tmp.path());
    let text = rep_line(100);
    let folded = fold_tool_output("bash", &text, false);
    assert!(
        folded.folded,
        "redundant text must fold via jcode home ledger"
    );
    let ref_id = folded.ref_id.expect("folded output carries a ref");
    let ledger_dir = tmp.path().join("folding");
    assert!(ledger_dir.join(&ref_id).exists(), "ledger entry on disk");
    assert_eq!(expand_ref(&ref_id).as_deref(), Some(text.as_str()));
    assert!(expand_ref("bogus").is_none());
    // Deterministic ref across the whole pipeline.
    let again = fold_tool_output("bash", &text, false);
    assert_eq!(again.ref_id.as_deref(), Some(ref_id.as_str()));
}

#[test]
fn fork_inherits_expansion_grants_only_for_its_parent_citations() {
    let dir = tmp_ledger("fork-grants");
    let text = rep_line(120);
    let ref_id = store_original(&dir, &text).unwrap();
    assert!(record_owner(&dir, &ref_id, "parent-session"));
    assert!(record_owner(&dir, &ref_id, "other-session"));

    let cited = cited_ref_ids(&format!(
        "some output\n[folded {ref_id} (original 10 bytes). Use the fold_expand tool \
         with ref {ref_id} to recover the full output.]"
    ));
    assert_eq!(cited, vec![ref_id.clone()]);

    // A fork of parent-session gets the grant.
    inherit_ref_grants_in(&dir, "fork-session", "parent-session", &cited);
    assert!(owned_by(&dir, &ref_id, "fork-session"));
    assert!(owned_by(&dir, &ref_id, "parent-session"));

    // A session that never owned the ref cannot pass the grant on, and a
    // never-seen ref grants nothing.
    inherit_ref_grants_in(&dir, "stranger", "unrelated-session", &cited);
    assert!(!owned_by(&dir, &ref_id, "stranger"));
    let unknown = vec!["0123456789abcdef-7.txt".to_string()];
    inherit_ref_grants_in(&dir, "stranger", "parent-session", &unknown);
    assert!(!owned_by(&dir, "0123456789abcdef-7.txt", "stranger"));
}

#[test]
fn history_citations_are_collected_from_text_and_tool_results() {
    let ref_a = "aaaaaaaaaaaaaaaa-100.txt".to_string();
    let ref_b = "bbbbbbbbbbbbbbbb-200.txt".to_string();
    let messages = vec![
        crate::session::StoredMessage {
            id: "msg-1".to_string(),
            role: crate::message::Role::Assistant,
            content: vec![crate::message::ContentBlock::Text {
                text: format!("[folded {ref_a} (original 100 bytes). Use …"),
                cache_control: None,
            }]
            .into(),
            display_role: None,
            timestamp: None,
            tool_duration_ms: None,
            token_usage: None,
        },
        crate::session::StoredMessage {
            id: "msg-2".to_string(),
            role: crate::message::Role::User,
            content: vec![crate::message::ContentBlock::ToolResult {
                tool_use_id: "t".into(),
                content: format!("[folded {ref_b} (original 200 bytes). Use …"),
                is_error: Some(false),
            }]
            .into(),
            display_role: None,
            timestamp: None,
            tool_duration_ms: None,
            token_usage: None,
        },
    ];
    let cited = refs_cited_in_messages(&messages);
    assert_eq!(cited, vec![ref_a, ref_b]);
}
