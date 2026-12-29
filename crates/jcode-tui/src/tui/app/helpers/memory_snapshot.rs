//! Memory counts for the Overview: one row per scope in active use.

use std::sync::Mutex;
use std::time::Duration;

/// Memory counts for the Overview: one row per scope in active use. The
/// renderer turns them into a single `N project · M global` counts row, so
/// no preview text loads here (issue #491). Project rows read the same store
/// the memory tool writes, scoped to the session working dir like the
/// removed `gather_memory_info` loader did.
pub(in crate::tui::app) fn overview_memory_rows_cached(
    working_dir: Option<&str>,
) -> Vec<crate::tui::info_widget::MemoryRow> {
    overview_memory_snapshot(working_dir)
        .map(|snapshot| snapshot.rows)
        .unwrap_or_default()
}

struct MemorySnapshot {
    rows: Vec<crate::tui::info_widget::MemoryRow>,
}

// Rows clone per frame; cheap enough for a five-row HUD list.
impl Clone for MemorySnapshot {
    fn clone(&self) -> Self {
        Self {
            rows: self.rows.clone(),
        }
    }
}

fn overview_memory_snapshot(working_dir: Option<&str>) -> Option<MemorySnapshot> {
    use std::time::Instant;

    // Keyed by project dir (a global entry would keep serving another
    // project's counts while fresh) plus an in-progress flag so expired
    // frames do not spawn duplicate loader threads.
    type Entry = (Instant, MemorySnapshot, bool);
    static CACHE: Mutex<Option<(String, Entry)>> = Mutex::new(None);
    const TTL: Duration = Duration::from_secs(5);
    let key = working_dir
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or("")
        .to_string();

    fn fetch(working_dir: Option<&str>) -> MemorySnapshot {
        let manager = match working_dir.map(str::trim).filter(|dir| !dir.is_empty()) {
            Some(dir) => crate::memory::MemoryManager::new().with_project_dir(dir),
            None => crate::memory::MemoryManager::new(),
        };
        // Load each graph once; the counts come straight from the loaded
        // graph, never a second read.
        let project_graph = manager.load_project_graph().ok();
        let global_graph = manager.load_global_graph().ok();
        // One count row per scope in active use; project first so locally
        // relevant memories lead the counts row.
        let mut rows: Vec<crate::tui::info_widget::MemoryRow> = Vec::new();
        for (scope, graph) in [
            (
                crate::tui::info_widget::MemoryScope::Project,
                project_graph.as_ref(),
            ),
            (
                crate::tui::info_widget::MemoryScope::Global,
                global_graph.as_ref(),
            ),
        ] {
            let Some(graph) = graph else {
                continue;
            };
            let active = graph.memories.values().filter(|entry| entry.active).count();
            if active > 0 {
                rows.push(crate::tui::info_widget::MemoryRow {
                    preview: active.to_string(),
                    scope,
                });
            }
        }
        MemorySnapshot { rows }
    }

    // Test binaries never touch the frame-thread refresh path: background
    // threads would make the suite parallel-unsafe (see
    // `spawn_ambient_info_refresh`). Tests seed the cache explicitly.
    #[cfg(test)]
    {
        let _ = (TTL, fetch, working_dir);
        CACHE
            .lock()
            .ok()
            .filter(|guard| guard.as_ref().is_some_and(|(k, _)| k == &key))
            .and_then(|guard| guard.as_ref().map(|(_, (_, snapshot, _))| snapshot.clone()))
    }

    #[cfg(not(test))]
    {
        if let Ok(mut guard) = CACHE.lock() {
            // Fresh: serve. Refreshing: serve the stale entry, no new thread.
            let entry = guard.as_ref().filter(|(k, _)| k == &key);
            match entry {
                Some((_, (_, snapshot, true))) => return Some(snapshot.clone()),
                Some((_, (ts, snapshot, _))) if ts.elapsed() < TTL => {
                    return Some(snapshot.clone());
                }
                _ => {}
            }
            // Pending marker goes in *before* spawn: a cold cache must not
            // start a loader thread per frame until the first read lands.
            let stale = guard
                .as_ref()
                .filter(|(k, _)| k == &key)
                .map(|(_, (_, s, _))| s.clone());
            *guard = Some((
                key.clone(),
                (
                    Instant::now(),
                    stale.clone().unwrap_or(MemorySnapshot { rows: Vec::new() }),
                    true,
                ),
            ));
            let working_dir = working_dir.map(str::to_string);
            let key = key.clone();
            std::thread::spawn(move || {
                let snapshot = fetch(working_dir.as_deref());
                if let Ok(mut guard) = CACHE.lock()
                    // Ignore superseded loads: the directory changed mid-read.
                    && guard.as_ref().is_some_and(|(k, _)| k == &key)
                {
                    *guard = Some((key, (Instant::now(), snapshot, false)));
                }
            });
            return stale;
        }
        None
    }
}
