use super::*;

/// Serialize spawn admission through member registration within one swarm.
/// Without a reservation or lock, many recursive agents can all observe the same
/// free slot and burst past the configured limit before any child is registered.
/// Weak entries avoid retaining locks for swarms that are no longer active.
pub(super) fn spawn_admission_lock(swarm_id: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Weak<Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(swarm_id).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(swarm_id.to_string(), Arc::downgrade(&lock));
    lock
}
