//! Per-key undo journal for memory-store writes made by an armed
//! memory-optimize pass.
//!
//! The pass mutates the real stores through ordinary tool calls, each of
//! which saves immediately. When the pass later fails, its writes must be
//! undone without discarding changes other sessions saved in the meantime,
//! so the journal records the net effect of the writes the pass itself made
//! and replays that delta onto the current store at rollback. Writes from
//! other writers are not journaled: one daemon process hosts many sessions,
//! so the save chokepoint sees their writes too and only the owning session's
//! writes belong to the pass. The journal lives in process memory only: a
//! snapshot file under a shared temp directory would expose the store's
//! private contents to other local users.

use crate::memory_graph::{Edge, GRAPH_VERSION, MemoryGraph};
use crate::memory_types::MemoryStore;
use crate::storage;
use anyhow::{Result, anyhow};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Map inside a `MemoryGraph` that a journaled key belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum MapKind {
    Memories,
    Tags,
    Clusters,
    Edges,
    ReverseEdges,
}

/// Net effect of a journaled change, per store key, as JSON-encoded values:
/// values the pass added or rewrote, and values the pass removed or replaced.
/// Replaying only this delta leaves every other session's concurrent write in
/// place; a pre-image alone would overwrite them.
#[derive(Debug, Default)]
struct VecDelta {
    added: Vec<String>,
    removed: Vec<String>,
    /// The key already existed before the pass first touched it.
    existed: bool,
    /// The key was present in the last state this journal recorded for it.
    /// `forget` removes whole keys from `edges` and `reverse_edges`, so a
    /// missing key in a later write can mean the pass deleted it; restoring
    /// then needs to recreate the key instead of skipping it.
    present: bool,
}

/// Net effect of the pass on one key of a single-value map: the value the key
/// had before the pass first touched it and the value the pass left behind.
/// Rollback replays this only while the store still holds the pass's value, so
/// a later write from another session wins.
#[derive(Debug)]
struct KeyDelta {
    /// JSON of the value before the pass first touched the key; `None` when
    /// the key did not exist yet.
    original: Option<String>,
    /// JSON of the value the pass last wrote; `None` when the pass deleted it.
    written: Option<String>,
}

/// Journal state for one store file.
#[derive(Debug, Default)]
struct StoreState {
    /// Set when the baseline could not be read; rollback skips this store.
    poisoned: bool,
    /// Net add/remove effect per key of the single-value maps.
    keyed: HashMap<MapKind, HashMap<String, KeyDelta>>,
    /// Net add/remove effect per key of the `Vec`-valued maps.
    vecs: HashMap<MapKind, HashMap<String, VecDelta>>,
    // Graph metadata is deliberately not journaled: it only holds counters
    // (retrieval_count and friends) that other sessions bump too, so
    // restoring it would erase their activity for no content gain.
}

#[derive(Debug, Default)]
struct Journal {
    /// Session that owns the running pass. Only its writes are journaled.
    owner: String,
    stores: HashMap<PathBuf, StoreState>,
}

static JOURNAL: OnceLock<Mutex<Option<Journal>>> = OnceLock::new();

fn journal() -> &'static Mutex<Option<Journal>> {
    JOURNAL.get_or_init(|| Mutex::new(None))
}

/// Arm the journal for a new optimize pass owned by `owner`. Returns false
/// when a pass in this process already owns it; the new pass then runs
/// without rollback rather than interleaving two passes into one journal.
pub fn arm(owner: impl Into<String>) -> bool {
    match journal().lock() {
        Ok(mut guard) if guard.is_none() => {
            *guard = Some(Journal {
                owner: owner.into(),
                ..Journal::default()
            });
            true
        }
        _ => false,
    }
}

#[cfg(test)]
fn is_armed() -> bool {
    journal().lock().is_ok_and(|guard| guard.is_some())
}

/// Drop the journal without restoring anything: the pass committed.
pub fn discard() {
    if let Ok(mut guard) = journal().lock() {
        *guard = None;
    }
}

/// Replay the pass's own net deltas onto the current store files. Consumes
/// the journal. Only values this pass added or removed are undone, so a key
/// another session wrote in the meantime keeps that write. Returns the number
/// of keys corrected. A store whose baseline was unreadable is skipped; that
/// condition was reported when its first write was journaled.
pub fn rollback() -> Result<usize> {
    let mut guard = journal()
        .lock()
        .map_err(|_| anyhow!("memory undo journal lock poisoned"))?;
    let Some(journal) = guard.take() else {
        return Ok(0);
    };
    let mut restored = 0;
    let mut failures = Vec::new();
    for (path, state) in journal.stores {
        if state.poisoned || (state.keyed.is_empty() && state.vecs.is_empty()) {
            continue;
        }
        match restore_store(&path, &state) {
            Ok(count) => restored += count,
            Err(error) => failures.push(format!("{}: {error}", path.display())),
        }
    }
    if failures.is_empty() {
        Ok(restored)
    } else {
        Err(anyhow!(failures.join("; ")))
    }
}

/// Record one armed save of `graph` to `path` by `writer`. The delta is taken
/// against the store as it was *just before this write*, so the journal holds
/// exactly what the pass changed and rollback can undo it without touching
/// what other sessions write afterwards. Called by the save chokepoints in
/// `crate::memory` before the write hits disk; a no-op unless a pass armed the
/// journal and `writer` is the session that owns it.
pub(super) fn record_write(path: &Path, graph: &MemoryGraph, writer: Option<&str>) {
    let Ok(mut guard) = journal().lock() else {
        return;
    };
    let Some(journal) = guard.as_mut() else {
        return;
    };
    // Another session shares this process and its save must not become the
    // pass's delta, or rollback would erase its work.
    if writer != Some(journal.owner.as_str()) {
        return;
    }
    let state = journal.stores.entry(path.to_path_buf()).or_default();
    if state.poisoned {
        return;
    }
    let before = match read_baseline(path) {
        Ok(before) => before,
        Err(error) => {
            state.poisoned = true;
            crate::logging::warn(&format!(
                "Memory optimize: cannot journal {} for rollback: {error}",
                path.display()
            ));
            return;
        }
    };
    record_keyed(&before.memories, &graph.memories, MapKind::Memories, state);
    record_keyed(&before.tags, &graph.tags, MapKind::Tags, state);
    record_keyed(&before.clusters, &graph.clusters, MapKind::Clusters, state);
    record_vec(&before.edges, &graph.edges, MapKind::Edges, state);
    record_vec(
        &before.reverse_edges,
        &graph.reverse_edges,
        MapKind::ReverseEdges,
        state,
    );
}

fn read_baseline(path: &Path) -> Result<MemoryGraph> {
    if !path.exists() {
        return Ok(MemoryGraph::new());
    }
    match storage::read_json::<MemoryGraph>(path) {
        Ok(graph) if graph.graph_version == GRAPH_VERSION => Ok(graph),
        _ => {
            let store: MemoryStore = storage::read_json(path)?;
            Ok(MemoryGraph::from_legacy_store(store))
        }
    }
}

fn json_of<T: serde::Serialize>(value: &T) -> Option<String> {
    match serde_json::to_string(value) {
        Ok(json) => Some(json),
        Err(error) => {
            crate::logging::warn(&format!(
                "Memory optimize: cannot encode a journaled value: {error}"
            ));
            None
        }
    }
}

/// JSON of `value` for the single-value maps, without fields the store derives
/// itself. `search_text` is recomputed from content and tags on every load and
/// re-saved, so a plain byte comparison would read that normalization as
/// another writer's change and refuse to undo the pass's own edit.
fn content_json<T: serde::Serialize>(value: &T) -> Option<String> {
    let mut value = match serde_json::to_value(value) {
        Ok(value) => value,
        Err(error) => {
            crate::logging::warn(&format!(
                "Memory optimize: cannot encode a journaled value: {error}"
            ));
            return None;
        }
    };
    if let Some(object) = value.as_object_mut() {
        object.remove("search_text");
    }
    json_of(&value)
}

fn record_keyed<T: serde::Serialize>(
    before: &HashMap<String, T>,
    new: &HashMap<String, T>,
    kind: MapKind,
    state: &mut StoreState,
) {
    let deltas = state.keyed.entry(kind).or_default();
    let mut keys: Vec<&String> = before.keys().chain(new.keys()).collect();
    keys.sort_unstable();
    keys.dedup();
    for key in keys {
        // Both sides must be representable as JSON: a missing half would make
        // the delta drop a value rollback cannot reconstruct, while skipping
        // the key only leaves the pass's change in place.
        let (old, now) = match (before.get(key), new.get(key)) {
            (Some(old), Some(value)) => match (content_json(old), content_json(value)) {
                (Some(old_json), Some(new_json)) => (Some(old_json), Some(new_json)),
                _ => continue,
            },
            (Some(old), None) => match content_json(old) {
                Some(old_json) => (Some(old_json), None),
                None => continue,
            },
            (None, Some(value)) => match content_json(value) {
                Some(new_json) => (None, Some(new_json)),
                None => continue,
            },
            (None, None) => continue,
        };
        if old == now {
            continue;
        }
        let delta = deltas.entry(key.clone()).or_insert_with(|| KeyDelta {
            original: old.clone(),
            written: old.clone(),
        });
        // The original stays as the first sighting: rollback must return the
        // key to how the pass found it, not to an intermediate pass state.
        delta.written = now;
    }
}

/// Cancel opposite deltas so the journal keeps only the pass's net effect.
/// A value the pass added and later removed would otherwise sit in both
/// lists, and rollback's add-first order would resurrect a link to a memory
/// the rollback itself removed. Both retains must test the pre-cancellation
/// lists, so compute the survivors before assigning either side.
fn cancel_opposite(delta: &mut VecDelta) {
    let added = delta
        .added
        .iter()
        .filter(|json| !delta.removed.contains(*json))
        .cloned()
        .collect::<Vec<_>>();
    let removed = delta
        .removed
        .iter()
        .filter(|json| !delta.added.contains(*json))
        .cloned()
        .collect::<Vec<_>>();
    delta.added = added;
    delta.removed = removed;
}

fn record_vec<T: serde::Serialize>(
    baseline: &HashMap<String, Vec<T>>,
    new: &HashMap<String, Vec<T>>,
    kind: MapKind,
    state: &mut StoreState,
) {
    let mut keys: Vec<&String> = baseline.keys().chain(new.keys()).collect();
    keys.sort_unstable();
    keys.dedup();
    let deltas = state.vecs.entry(kind).or_default();
    for key in keys {
        let delta = deltas.entry(key.clone()).or_default();
        // Remember whether the key existed before the pass so rollback can drop
        // a list the pass created instead of leaving it empty.
        if baseline.contains_key(key) {
            delta.existed = true;
        }
        // A key this write removed outright (forget drops whole edge keys)
        // must be recreated at rollback. A key missing again after the pass
        // recreated it nets out to nothing: its adds are cancelled below and
        // `present` then guards the store-removal case.
        delta.present = new.contains_key(key);
        if let Some(new_list) = new.get(key) {
            for item in new_list {
                let Some(item_json) = json_of(item) else {
                    continue;
                };
                let in_baseline = baseline.get(key).is_some_and(|list| {
                    list.iter()
                        .any(|old| json_of(old).as_deref() == Some(item_json.as_str()))
                });
                if !in_baseline && !delta.added.contains(&item_json) {
                    delta.added.push(item_json);
                }
            }
        }
        if let Some(base_list) = baseline.get(key) {
            for item in base_list {
                let Some(item_json) = json_of(item) else {
                    continue;
                };
                let in_new = new.get(key).is_some_and(|list| {
                    list.iter()
                        .any(|current| json_of(current).as_deref() == Some(item_json.as_str()))
                });
                if !in_new && !delta.removed.contains(&item_json) {
                    delta.removed.push(item_json);
                }
            }
        }
        cancel_opposite(delta);
    }
}

fn restore_store(path: &Path, state: &StoreState) -> Result<usize> {
    // The pass wrote this file, so it exists unless another writer deleted
    // it afterwards; restoring into a fresh graph then recreates it.
    let mut current = if path.exists() {
        storage::read_json::<MemoryGraph>(path)?
    } else {
        MemoryGraph::new()
    };
    let mut restored = 0;
    for (kind, keys) in &state.keyed {
        for (key, delta) in keys {
            let corrected = match kind {
                MapKind::Memories => restore_keyed(&mut current.memories, key, delta)?,
                MapKind::Tags => restore_keyed(&mut current.tags, key, delta)?,
                MapKind::Clusters => restore_keyed(&mut current.clusters, key, delta)?,
                MapKind::Edges | MapKind::ReverseEdges => false,
            };
            if corrected {
                restored += 1;
            }
        }
    }
    for (kind, keys) in &state.vecs {
        for (key, delta) in keys {
            // A key that existed before the pass and nets out to nothing needs
            // no work. A key the pass created must not linger as an empty
            // list even when its adds and removes cancel, so it still runs.
            if delta.added.is_empty() && delta.removed.is_empty() && delta.existed {
                continue;
            }
            // A key the pass created from scratch must not linger as an empty
            // list, so the restore needs to know it had no baseline entry.
            let baseline_had_key = delta.existed;
            match kind {
                MapKind::Edges => {
                    // A restored forward edge must still point somewhere: the
                    // pass only removed the edge, so the far end's absence from
                    // the current graph means another session forgot that node
                    // while the pass ran. Resurrecting the link would leave the
                    // saved store with a link to nowhere (greptile
                    // PRRT_kwDOQz8JRs7KIcng). The near end is the edges key
                    // itself; the keyed restore above already ensured it.
                    let target_exists = |json: &str| {
                        // Unparseable journal entry: the graph's own edge format
                        // should always decode. A miss here means the store
                        // shape changed under us; restore nothing rather than
                        // risk a dangling link.
                        serde_json::from_str::<Edge>(json).is_ok_and(|edge| {
                            current.memories.contains_key(&edge.target)
                                || current.tags.contains_key(&edge.target)
                                || current.clusters.contains_key(&edge.target)
                        })
                    };
                    restore_vec_delta_guarded::<Edge>(
                        &mut current.edges,
                        key,
                        delta,
                        baseline_had_key,
                        &target_exists,
                    )?
                }
                MapKind::ReverseEdges => {
                    // A restored reverse edge names its source node in the
                    // serialized item itself; the target end is the edges
                    // key, which exists by definition (the map holds it).
                    let source_exists = |json: &str| {
                        serde_json::from_str::<String>(json).is_ok_and(|source| {
                            current.memories.contains_key(&source)
                                || current.tags.contains_key(&source)
                                || current.clusters.contains_key(&source)
                        })
                    };
                    restore_vec_delta_guarded::<String>(
                        &mut current.reverse_edges,
                        key,
                        delta,
                        baseline_had_key,
                        &source_exists,
                    )?
                }
                _ => {}
            }
            restored += 1;
        }
    }
    storage::write_json(path, &current)?;
    super::cache::cache_graph(path.to_path_buf(), &current);
    Ok(restored)
}

fn restore_keyed<T: serde::Serialize + serde::de::DeserializeOwned>(
    map: &mut HashMap<String, T>,
    key: &str,
    delta: &KeyDelta,
) -> Result<bool> {
    // Only the value the pass itself left behind is ours to undo. If the key
    // now holds anything else, another session wrote it afterwards and that
    // write wins.
    let held = map.get(key).and_then(content_json);
    if held != delta.written {
        return Ok(false);
    }
    match &delta.original {
        Some(json) => {
            let value: T = serde_json::from_str(json)?;
            map.insert(key.to_string(), value);
        }
        None => {
            map.remove(key);
        }
    }
    Ok(true)
}

fn restore_vec_delta<T: serde::Serialize + serde::de::DeserializeOwned>(
    map: &mut HashMap<String, Vec<T>>,
    key: &str,
    delta: &VecDelta,
    baseline_had_key: bool,
) -> Result<()> {
    restore_vec_delta_guarded(map, key, delta, baseline_had_key, &|_| true)
}

/// Same as [`restore_vec_delta`], but `target_exists` gates each restored
/// link item. The serialized item is passed for inspection; the closure decides
/// whether the link's far end still exists in the current graph.
fn restore_vec_delta_guarded<T: serde::Serialize + serde::de::DeserializeOwned>(
    map: &mut HashMap<String, Vec<T>>,
    key: &str,
    delta: &VecDelta,
    baseline_had_key: bool,
    target_exists: &dyn Fn(&str) -> bool,
) -> Result<()> {
    // The pass removed this key outright (forget drops whole edge keys), so
    // the removal must be undone even though the key is gone from the store.
    // A key the pass created and then removed nets out to nothing:
    // cancellation empties its `removed` list and the guard below leaves the
    // key dead. A concurrent deletion by another session that removed a key
    // the pass never removed keeps winning: `removed` is empty there.
    if !map.contains_key(key) && !delta.present && !delta.removed.is_empty() {
        map.insert(key.to_string(), Vec::new());
    }
    let Some(list) = map.get_mut(key) else {
        // The whole key is gone from the current store and the pass did not
        // remove it: another writer deleted it after the pass. Respect that
        // deletion instead of resurrecting the pre-pass items.
        return Ok(());
    };
    list.retain(|item| serde_json::to_string(item).is_ok_and(|json| !delta.added.contains(&json)));
    for json in &delta.removed {
        // A link the pass removed is only restored when its far end survived:
        // another session may have forgotten that node while the pass ran, and
        // recreating the link would leave it pointing at nothing. The edges
        // map's keys are the near end, so the source end exists by definition
        // (either it was never removed, or the keyed restore above recreated
        // it); only the target needs checking.
        if !target_exists(json) {
            continue;
        }
        let present = list
            .iter()
            .any(|item| serde_json::to_string(item).is_ok_and(|current| current == *json));
        if !present {
            list.push(serde_json::from_str(json)?);
        }
    }
    // A key the pass created from scratch must not linger as an empty list.
    if list.is_empty() && !baseline_had_key {
        map.remove(key);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_graph::EdgeKind;
    use crate::memory_types::{MemoryCategory, MemoryEntry};
    use std::collections::HashSet;

    // The journal is process-global; serialize the tests that touch it.
    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct ArmedGuard;
    impl Drop for ArmedGuard {
        fn drop(&mut self) {
            discard();
        }
    }

    fn armed() -> ArmedGuard {
        assert!(arm("pass-session"), "journal should be free to arm");
        ArmedGuard
    }

    fn entry(id: &str, content: &str) -> MemoryEntry {
        let mut value = MemoryEntry::new(MemoryCategory::Fact, content);
        value.id = id.to_string();
        value
    }

    fn graph_with(entries: &[(&str, &str)]) -> MemoryGraph {
        let mut graph = MemoryGraph::new();
        for (id, content) in entries {
            graph.memories.insert(id.to_string(), entry(id, content));
        }
        graph
    }

    // Pass-style write: journal first, then persist, mirroring the order
    // the save chokepoints use.
    fn pass_save(path: &Path, graph: &MemoryGraph) {
        record_write(path, graph, Some("pass-session"));
        storage::write_json(path, graph).unwrap();
    }

    // Other-session write: no journaling, like a separate process would do.
    fn other_session_save(path: &Path, graph: &MemoryGraph) {
        storage::write_json(path, graph).unwrap();
    }

    fn load(path: &Path) -> MemoryGraph {
        storage::read_json(path).unwrap()
    }

    #[test]
    fn rollback_reverts_only_pass_changes() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let baseline = graph_with(&[("m1", "old one"), ("m2", "keep me")]);
        other_session_save(&path, &baseline);

        let _guard = armed();
        let mut pass = baseline.clone();
        pass.memories.get_mut("m1").unwrap().content = "rewritten".into();
        pass.memories.insert("m3".into(), entry("m3", "pass added"));
        pass.memories.remove("m2");
        pass_save(&path, &pass);

        let mut concurrent = load(&path);
        concurrent
            .memories
            .insert("m9".into(), entry("m9", "other session"));
        other_session_save(&path, &concurrent);

        assert!(rollback().unwrap() >= 3);
        let after = load(&path);
        assert_eq!(after.memories["m1"].content, "old one");
        assert!(after.memories.contains_key("m2"), "pass deletion reverted");
        assert!(!after.memories.contains_key("m3"), "pass addition reverted");
        assert!(
            after.memories.contains_key("m9"),
            "concurrent write from another session survives"
        );
    }

    #[test]
    fn rollback_keeps_concurrent_edge_additions() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let edge = |target: &str| Edge::new(target, EdgeKind::HasTag);
        let mut baseline = MemoryGraph::new();
        baseline.edges.insert("m1".into(), vec![edge("m2")]);
        baseline
            .reverse_edges
            .insert("m2".into(), vec!["m1".into()]);
        other_session_save(&path, &baseline);

        let _guard = armed();
        let mut pass = baseline.clone();
        pass.edges.get_mut("m1").unwrap().push(edge("m3"));
        pass.reverse_edges.insert("m3".into(), vec!["m1".into()]);
        pass_save(&path, &pass);

        let mut concurrent = load(&path);
        concurrent.edges.get_mut("m1").unwrap().push(edge("m4"));
        concurrent
            .reverse_edges
            .insert("m4".into(), vec!["m1".into()]);
        other_session_save(&path, &concurrent);

        assert!(rollback().unwrap() >= 1);
        let after = load(&path);
        let targets: HashSet<_> = after.edges["m1"].iter().map(|e| e.target.clone()).collect();
        assert!(targets.contains("m2"));
        assert!(targets.contains("m4"), "concurrent edge survives");
        assert!(!targets.contains("m3"), "pass edge reverted");
        assert!(
            !after.reverse_edges.contains_key("m3"),
            "reverse key created by the pass is removed, not left empty"
        );
        assert_eq!(after.reverse_edges["m4"], vec!["m1".to_string()]);
    }

    /// A link the pass removed is restored only when its far end still exists
    /// after the memory entries are restored. Another session may have removed
    /// the target while the pass ran; recreating the link would leave the
    /// saved store with a link to nowhere (greptile PRRT_kwDOQz8JRs7KIcng).
    /// Both directions are covered: forward edges check their `target` node,
    /// reverse edges check the source node named by the restored item.
    #[test]
    fn rollback_skips_links_to_forgotten_nodes() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let edge = |target: &str| Edge::new(target, EdgeKind::HasTag);
        let mut baseline = graph_with(&[("a", "keeps link"), ("b", "forgotten later")]);
        baseline.edges.insert("a".into(), vec![edge("b")]);
        baseline.reverse_edges.insert("b".into(), vec!["a".into()]);
        other_session_save(&path, &baseline);

        let _guard = armed();
        // The pass forgets memory `a` (dropping its edge list wholesale) and
        // stays armed; the journal records the removed edge for restoration.
        let mut pass = baseline.clone();
        pass.memories.remove("a");
        pass.edges.remove("a");
        pass.reverse_edges.get_mut("b").unwrap().clear();
        pass_save(&path, &pass);

        // Meanwhile another session forgets memory `b`.
        let mut concurrent = load(&path);
        concurrent.memories.remove("b");
        concurrent.edges.remove("b");
        concurrent.reverse_edges.remove("b");
        other_session_save(&path, &concurrent);

        assert!(rollback().unwrap() >= 1);
        let after = load(&path);
        // Memory `a` is restored, but its link to the deleted `b` is not.
        assert!(after.memories.contains_key("a"));
        assert!(
            !after.memories.contains_key("b"),
            "other session's deletion keeps winning"
        );
        assert!(
            !after.edges.contains_key("a") || after.edges["a"].is_empty(),
            "a link to a deleted node must not be restored"
        );
        assert!(
            !after.reverse_edges.contains_key("b") || after.reverse_edges["b"].is_empty(),
            "a reverse link naming a deleted node must not be restored"
        );
    }

    #[test]
    fn second_arm_is_refused_until_discard() {
        let _lock = test_lock();
        assert!(arm("pass-session"));
        assert!(
            !arm("pass-session"),
            "a second pass must not interleave into the journal"
        );
        assert!(is_armed());
        discard();
        assert!(!is_armed());
        assert!(arm("pass-session"));
        discard();
    }

    #[test]
    fn other_session_writes_are_not_journaled() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let baseline = graph_with(&[("m1", "old")]);
        other_session_save(&path, &baseline);

        let _guard = armed();
        let mut pass = baseline.clone();
        pass.memories.insert("m3".into(), entry("m3", "pass added"));
        pass_save(&path, &pass);

        // Same process, different session: the daemon hosts both.
        let mut other = load(&path);
        other
            .memories
            .insert("m9".into(), entry("m9", "other session"));
        record_write(&path, &other, Some("other-session"));
        other_session_save(&path, &other);

        assert!(rollback().unwrap() >= 1);
        let after = load(&path);
        assert!(after.memories.contains_key("m1"));
        assert!(!after.memories.contains_key("m3"), "pass addition reverted");
        assert!(
            after.memories.contains_key("m9"),
            "another session's write is not the pass's delta"
        );
    }

    #[test]
    fn unarmed_writes_are_ignored() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let baseline = graph_with(&[("m1", "old")]);
        other_session_save(&path, &baseline);
        assert!(!is_armed());
        let mut changed = baseline.clone();
        changed.memories.insert("m2".into(), entry("m2", "x"));
        pass_save(&path, &changed);
        assert_eq!(
            rollback().unwrap(),
            0,
            "nothing was journaled outside an armed pass"
        );
        let after = load(&path);
        assert!(
            after.memories.contains_key("m2"),
            "the save itself must persist normally"
        );
    }

    #[test]
    fn unreadable_baseline_disables_rollback_for_that_store() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        std::fs::write(&path, "not a graph").unwrap();
        let _guard = armed();
        pass_save(&path, &graph_with(&[("m1", "rewritten")]));
        assert_eq!(rollback().unwrap(), 0, "poisoned store is skipped");
        let after = load(&path);
        assert!(
            after.memories.contains_key("m1"),
            "pass write kept, no rollback attempted"
        );
    }

    #[test]
    fn store_created_by_the_pass_rolls_back_to_empty() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let _guard = armed();
        pass_save(&path, &graph_with(&[("m1", "new store")]));
        assert_eq!(rollback().unwrap(), 1);
        let after = load(&path);
        assert!(after.memories.is_empty());
    }

    #[test]
    fn rollback_recreates_edge_keys_forget_removed_wholesale() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let edge = |target: &str| Edge::new(target, EdgeKind::HasTag);
        let mut baseline = graph_with(&[("m1", "linked"), ("t1", "tag one")]);
        baseline.edges.insert("m1".into(), vec![edge("t1")]);
        baseline
            .reverse_edges
            .insert("t1".into(), vec!["m1".into()]);
        other_session_save(&path, &baseline);

        let _guard = armed();
        // The pass forgets both memories: remove_memory drops m1's whole
        // forward-edge key and t1's whole reverse-edge key.
        let mut pass = baseline.clone();
        pass.remove_memory("m1");
        pass.remove_memory("t1");
        pass_save(&path, &pass);

        rollback().unwrap();
        let after = load(&path);
        assert!(after.memories.contains_key("m1"), "memory restored");
        assert!(after.memories.contains_key("t1"), "tag memory restored");
        assert_eq!(
            after.edges.get("m1").map(Vec::len),
            Some(1),
            "forward-edge key the pass removed must come back with its link"
        );
        assert_eq!(
            after.reverse_edges.get("t1").map(Vec::len),
            Some(1),
            "reverse-edge key the pass removed must come back with its link"
        );
    }

    #[test]
    fn rollback_leaves_links_the_pass_added_then_forgot_dead() {
        let _lock = test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.json");
        let edge = |target: &str| Edge::new(target, EdgeKind::HasTag);
        let baseline = graph_with(&[("m1", "keeper")]);
        other_session_save(&path, &baseline);

        let _guard = armed();
        // First pass write: remember a new memory and link it to m1.
        let mut pass = baseline.clone();
        pass.memories
            .insert("m2".into(), entry("m2", "replacement"));
        pass.edges.insert("m1".into(), vec![edge("m2")]);
        pass.reverse_edges.insert("m2".into(), vec!["m1".into()]);
        pass_save(&path, &pass);
        // Second pass write: forget the replacement, dropping the link again.
        pass.remove_memory("m2");
        pass_save(&path, &pass);

        rollback().unwrap();
        let after = load(&path);
        assert!(
            !after.memories.contains_key("m2"),
            "pass-added memory stays forgotten"
        );
        let stale = after
            .edges
            .get("m1")
            .is_some_and(|list| list.iter().any(|e| e.target == "m2"));
        assert!(
            !stale,
            "rollback must not resurrect a link to a memory it removed"
        );
        assert!(
            !after.reverse_edges.contains_key("m2"),
            "reverse key for the forgotten memory stays gone"
        );
    }
}
