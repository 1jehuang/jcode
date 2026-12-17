//! The account API drops the entire array over either limit. Send full small
//! lists unchanged, or a window of real tasks with independent exact totals.
use super::*;
use crate::todo::{TodoItem, TodoPlan, TodoUserAuth, canonical_todo_status, derive_session_title};
use jcode_todo_policy::store::{TodoFile, todo_file_path};
use serde_json::value::{RawValue, to_raw_value};
use std::collections::VecDeque;

const MAX_ITEMS: usize = 200;
const MAX_JSON_UNITS: usize = 32_768;
const MAX_PLAN_UNITS: usize = 4096;

#[derive(Debug, Default, Serialize)]
pub(super) struct Snapshot {
    #[serde(skip)]
    pub(super) title: Option<String>,
    #[serde(skip)]
    pub(super) sidecars: Option<Sidecars>,
    #[serde(skip_serializing_if = "Option::is_none")]
    todos: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    todo_plan: Option<TodoPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    todo_progress: Option<Progress>,
}

#[derive(Debug, Default, Serialize)]
struct Progress {
    done: u32,
    total: u32,
}

// Count the units *after* serde_json escaping, without serializing a potentially
// multi-megabyte field. A UTF-16 unit needs at most three UTF-8 bytes on wire.
fn prefix(text: &str, mut units: usize) -> String {
    let mut end = 0;
    for c in text.chars() {
        let cost = match c {
            '"' | '\\' | '\x08' | '\t' | '\n' | '\x0c' | '\r' => 2,
            '\0'..='\x1f' => 6,
            _ => c.len_utf16(),
        };
        if cost > units {
            break;
        }
        units -= cost;
        end += c.len_utf8();
    }
    text[..end].to_owned()
}

fn compact_plan(plan: TodoPlan) -> TodoPlan {
    // Reserve 128 units for field names, delimiters and the intent enum.
    TodoPlan {
        title: plan.title.map(|s| prefix(&s, 512)),
        user_intention: plan
            .user_intention
            .map(|s| prefix(&s, MAX_PLAN_UNITS - 512 - 128)),
        understands_user_intent: plan.understands_user_intent,
        ..Default::default()
    }
}

fn compact(item: &TodoItem, scale: usize) -> TodoItem {
    TodoItem {
        id: prefix(&item.id, 128),
        content: prefix(&item.content, 768 / scale),
        priority: prefix(&item.priority, 24),
        status: prefix(&item.status, 32),
        group: item.group.as_deref().map(|s| prefix(s, 160 / scale)),
        assigned_to: item.assigned_to.as_deref().map(|s| prefix(s, 128)),
        lane_owner: item.lane_owner.as_deref().map(|s| prefix(s, 16)),
        stage: item.stage,
        requires_user_auth: item.requires_user_auth.as_ref().map(|auth| TodoUserAuth {
            reason: prefix(auth.reason.trim(), 128 / scale),
        }),
        ..Default::default()
    }
}

fn encode(todos: &[TodoItem]) -> Option<Box<RawValue>> {
    if todos.len() > MAX_ITEMS {
        return None;
    }
    let json = to_raw_value(todos).ok()?;
    let text = json.get();
    (text.len() <= MAX_JSON_UNITS || text.encode_utf16().count() <= MAX_JSON_UNITS).then_some(json)
}

fn window<'a>(todos: &'a [TodoItem], progress: &Progress) -> Vec<&'a TodoItem> {
    let mut selected = Vec::new();
    if progress.done == progress.total {
        // No completion timestamps are stored. Show the tail in plan order.
        selected.extend(
            todos
                .iter()
                .rev()
                .filter(|t| {
                    progress.total == 0 || canonical_todo_status(&t.status) == Some("completed")
                })
                .take(8),
        );
        selected.reverse();
    } else {
        for rank in 0..3 {
            for t in todos {
                let priority = match canonical_todo_status(&t.status) {
                    Some("completed" | "cancelled") => continue,
                    Some("in_progress") => 0,
                    _ if t.requires_user_auth.is_some() => 1,
                    _ => 2,
                };
                if priority == rank {
                    selected.push(t);
                    if selected.len() == MAX_ITEMS {
                        return selected;
                    }
                }
            }
        }
    }
    selected
}

fn project(todos: &[TodoItem], source_bytes: usize) -> (Option<Box<RawValue>>, Option<Progress>) {
    // The store writes compact UTF-8. Don't re-encode megabytes of details.
    if source_bytes <= MAX_JSON_UNITS * 3
        && let Some(json) = encode(todos)
    {
        return (Some(json), None);
    }
    let mut progress = Progress::default();
    for t in todos {
        match canonical_todo_status(&t.status) {
            Some("cancelled") => continue,
            Some("completed") => progress.done += 1,
            _ => (),
        }
        progress.total += 1;
    }
    if todos.len() <= MAX_ITEMS {
        let all: Vec<_> = todos.iter().map(|t| compact(t, 1)).collect();
        if let Some(json) = encode(&all) {
            return (Some(json), Some(progress));
        }
    }
    let selected = window(todos, &progress);
    // Prefer preserving every open task to lengthy titles. If even short
    // titles don't fit, stop at the last whole task within the array budget.
    for scale in [1, 4, 12] {
        let mut rows = Vec::new();
        let mut units = 2;
        for item in &selected {
            let row = to_raw_value(&compact(item, scale)).expect("serializable todo");
            units += row.get().encode_utf16().count() + usize::from(!rows.is_empty());
            if units > MAX_JSON_UNITS {
                break;
            }
            rows.push(row);
        }
        if rows.len() == selected.len() || scale == 12 {
            return (to_raw_value(&rows).ok(), Some(progress));
        }
    }
    unreachable!()
}

// Cache only bounded projections, never task state. Include both sidecars and
// the full home path. Atomic replacements can have the same size and mtime.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Revision {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    inode: u64,
}

fn revision(path: &Path) -> std::io::Result<Option<Revision>> {
    let meta = match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    Ok(Some(Revision {
        modified: meta.modified()?,
        len: meta.len(),
        #[cfg(unix)]
        inode: std::os::unix::fs::MetadataExt::ino(&meta),
    }))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sidecars {
    todos: Option<Revision>,
    plan: Option<Revision>,
}

impl Sidecars {
    fn read(path: &Path, plan_path: &Path) -> Option<Self> {
        Some(Self {
            todos: revision(path).ok()?,
            plan: revision(plan_path).ok()?,
        })
    }
}

// A transcript ACK may come from a daemon that omits large plans entirely.
// Keep sidecar ACKs in the account/generation-scoped SyncMemory, not as new
// fields in mobile_sync.json that such a daemon would erase on every write.
pub(super) const WATCH_LIMIT: usize = 64;
#[derive(Default)]
pub(super) struct Watch(VecDeque<(String, Sidecars)>);

impl Watch {
    pub(super) fn changed(&mut self, home: &Path, id: &str, retry: bool) -> bool {
        let Some(current) = Sidecars::read(
            &todo_file_path(home, id, TodoFile::Todos),
            &todo_file_path(home, id, TodoFile::Plan),
        ) else {
            return false;
        };
        if let Some((_, sent)) = self.0.iter().find(|(key, _)| key == id) {
            return *sent != current;
        }
        // On takeover, catch recent edits even if the transcript was written
        // later. Never migrate every historical plan on upgrade or restart.
        if [current.todos, current.plan]
            .into_iter()
            .flatten()
            .any(|r| {
                retry || r.modified.elapsed().unwrap_or_default() <= Duration::from_secs(15 * 60)
            })
        {
            return true;
        }
        // Establish a baseline so a later deletion also propagates a clear.
        self.remember(id, current);
        false
    }

    pub(super) fn remember(&mut self, id: &str, sent: Sidecars) {
        self.0.retain(|(key, _)| key != id);
        self.0.push_front((id.to_owned(), sent));
        self.0.truncate(WATCH_LIMIT * 2);
    }
}

type CacheKey = (PathBuf, Sidecars);
static CACHE: Mutex<VecDeque<(CacheKey, Arc<Snapshot>)>> = Mutex::new(VecDeque::new());

// Unlike UI readers, never turn a corrupt or unreadable file into a clear.
fn read<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Option<(T, usize)> {
    match std::fs::read(path) {
        Ok(bytes) => Some((serde_json::from_slice(&bytes).ok()?, bytes.len())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some((T::default(), 0)),
        Err(_) => None,
    }
}

pub(super) fn load(session: &Session) -> Arc<Snapshot> {
    let id = &session.id;
    if !valid_session_id(id) {
        return Arc::default();
    }
    let Ok(home) = storage::jcode_dir() else {
        return Arc::default();
    };
    let path = todo_file_path(&home, id, TodoFile::Todos);
    let plan_path = todo_file_path(&home, id, TodoFile::Plan);
    let sidecars = Sidecars::read(&path, &plan_path);
    let key = sidecars
        .filter(|s| s.todos.is_some_and(|rev| rev.len > MAX_JSON_UNITS as u64))
        .map(|s| (path.clone(), s));
    if let Some(key) = &key {
        let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, snapshot)) = cache.iter().find(|(k, _)| k == key) {
            return Arc::clone(snapshot);
        }
    }
    let plan = read::<TodoPlan>(&plan_path).map(|(plan, _)| plan);
    let items = read::<Vec<TodoItem>>(&path);
    let title = derive_session_title(
        items.as_ref().map_or(&[], |(todos, _)| todos.as_slice()),
        plan.as_ref().unwrap_or(&TodoPlan::default()),
    )
    .map(|s| bounded_metadata(&s).to_owned());
    let (todos, todo_progress) = items
        .map(|(todos, len)| project(&todos, len))
        .unwrap_or_default();
    let snapshot = Arc::new(Snapshot {
        title,
        sidecars,
        todos,
        todo_plan: plan.map(compact_plan),
        todo_progress,
    });
    if let Some(key) = key
        && snapshot.todos.is_some()
        && snapshot.todo_plan.is_some()
    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|(k, _)| k.0 != path);
        cache.push_front((key, Arc::clone(&snapshot)));
        cache.truncate(8);
    }
    snapshot
}

#[cfg(test)]
#[path = "todo_payload_tests.rs"]
mod tests;
