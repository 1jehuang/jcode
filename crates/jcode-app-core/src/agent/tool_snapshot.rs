//! Share *already filtered* immutable tool prefixes, never tool implementations,
//! SDK handlers, permissions, or a decision about what a session may expose.
use super::ToolDefinition;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock, Weak};

pub(super) type ToolSnapshot = Arc<Vec<ToolDefinition>>;

// Local daemons often hold dozens of identical catalogs. This is just a
// bounded hint: collisions may cost a miss, and the last agent frees the
// entire Vec (including its allocation) even while a weak hint remains.
#[derive(Default)]
struct Catalogs {
    slots: [Mutex<Weak<Vec<ToolDefinition>>>; 32],
}

static DAEMON_CATALOGS: OnceLock<Catalogs> = OnceLock::new();

/// Only the CLI daemon opts in. In particular, do not pool across tenants
/// in a hosted agent gateway.
pub fn enable_daemon_tool_sharing() {
    DAEMON_CATALOGS.get_or_init(Catalogs::default);
}

pub(super) fn freeze(tools: Vec<ToolDefinition>) -> ToolSnapshot {
    match DAEMON_CATALOGS.get() {
        Some(catalogs) => catalogs.share(tools),
        None => Arc::new(tools),
    }
}

impl Catalogs {
    fn share(&self, tools: Vec<ToolDefinition>) -> ToolSnapshot {
        let mut key = DefaultHasher::new();
        for tool in &tools {
            tool.name.hash(&mut key);
            tool.defer_loading.hash(&mut key);
        }
        let slot = &self.slots[key.finish() as usize % self.slots.len()];
        let mut entry = slot.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(candidate) = entry.upgrade() {
            // Never compare (or drop) potentially large schemas under a lock.
            drop(entry);
            if candidate.len() == tools.len()
                && candidate
                    .iter()
                    .zip(&tools)
                    .all(|(a, b)| a.same_definition(b))
            {
                return candidate;
            }
            drop(candidate);
            entry = slot.lock().unwrap_or_else(|err| err.into_inner());
        }
        let frozen = Arc::new(tools);
        *entry = Arc::downgrade(&frozen);
        frozen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_exact_snapshots_share_and_neither_edits_nor_lifetime_leak() {
        let pool = Catalogs::default();
        let tools = vec![
            ToolDefinition::new("read", "inspect", json!({"items": [{"limit": 0.0}]})),
            ToolDefinition::new("write", "save", json!({})),
        ];
        let first = pool.share(tools.clone());
        let mut second = pool.share(tools.clone());
        assert!(Arc::ptr_eq(&first, &second));
        let weak = Arc::downgrade(&first);
        Arc::make_mut(&mut second).pop();
        assert_eq!(first.len(), 2);
        assert_eq!(second.len(), 1);
        drop(first);
        assert!(weak.upgrade().is_none());

        for change in 0..6 {
            let original = pool.share(tools.clone());
            let mut different = tools.clone();
            match change {
                0 => different[0].description.push('!'),
                1 => different[0].input_schema["items"][0]["limit"] = json!(-0.0),
                2 => different[0].input_schema = json!({"type": "string"}),
                3 => different[0].defer_loading = true,
                4 => different.reverse(),
                _ => different.truncate(1),
            }
            let expected = serde_json::to_vec(&different).unwrap();
            let other = pool.share(different);
            assert!(!Arc::ptr_eq(&original, &other));
            assert_eq!(serde_json::to_vec(&other).unwrap(), expected);
        }
    }
}
