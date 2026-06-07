//! 来自开源项目的 6 个高性能模式移植
//!
//! 1. Claude Code:  双约束文件缓存 (条目+字节上限)
//! 2. DeepSeek-TUI: Prefix稳定管理器 (SHA-256指纹)
//! 3. Crush:        版本化并发Map (atomic版本变更检测)
//! 4. DeepSeek-TUI: spawn_supervised (panic安全任务)
//! 5. Crush:        非阻塞事件发布 (channel满时跳过)
//! 6. DeepSeek-TUI: TranscriptCache (revision失效)

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

// ═══════════════════════════════════════════════════════════
// 1. Claude Code: FileStateCache — 双约束 LRU 文件缓存
//    原版: lru-cache, 100 entries + 25MB bytes
// ───────────────────────────────────────────────────────────

pub struct DualConstraintCache<V> {
    entries: HashMap<String, CacheEntry<V>>,
    order: VecDeque<String>,
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
}

impl<V: Clone> DualConstraintCache<V> {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries,
            max_bytes,
            total_bytes: 0,
        }
    }

    /// 从 Claude Code 移植: 双约束 (条目数 + 字节) 逐出
    pub fn get(&mut self, key: &str) -> Option<&V> {
        self.entries.get(key).map(|e| &e.value)
    }

    pub fn insert(&mut self, key: String, value: V, size_bytes: usize) {
        // Evict if needed (dual constraint)
        while self.order.len() >= self.max_entries
            || self.total_bytes + size_bytes > self.max_bytes
        {
            if let Some(old) = self.order.pop_front() {
                if let Some(entry) = self.entries.remove(&old) {
                    self.total_bytes = self.total_bytes.saturating_sub(entry.size_bytes);
                }
            } else {
                break;
            }
        }

        self.order.push_back(key.clone());
        self.entries.insert(key, CacheEntry { value, size_bytes });
        self.total_bytes += size_bytes;
    }

    pub fn len(&self) -> usize { self.entries.len() }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }
}

struct CacheEntry<V> {
    value: V,
    size_bytes: usize,
}

// ═══════════════════════════════════════════════════════════
// 2. DeepSeek-TUI: PrefixStabilityManager — SHA-256锁定
//    防止工具列表/schema变化导致缓存断裂
// ───────────────────────────────────────────────────────────

pub struct PrefixStabilityManager {
    system_hash: String,
    tools_hash: String,
    change_count: AtomicU64,
    check_count: AtomicU64,
}

impl PrefixStabilityManager {
    pub fn new() -> Self {
        Self {
            system_hash: String::new(),
            tools_hash: String::new(),
            change_count: AtomicU64::new(0),
            check_count: AtomicU64::new(0),
        }
    }

    /// 检查并更新前缀指纹 (DeepSeek-TUI 移植)
    pub fn check_and_update(&mut self, system_prompt: &str, tool_specs: &str) -> bool {
        self.check_count.fetch_add(1, Ordering::Relaxed);

        let new_system_hash = Self::sha256_fingerprint(system_prompt);
        let new_tools_hash = Self::sha256_fingerprint(tool_specs);

        let changed = new_system_hash != self.system_hash
            || new_tools_hash != self.tools_hash;

        if changed {
            self.change_count.fetch_add(1, Ordering::Relaxed);
            self.system_hash = new_system_hash;
            self.tools_hash = new_tools_hash;
        }

        changed
    }

    /// 前缀稳定性比率 (>95% = 优秀)
    pub fn stability_ratio(&self) -> f64 {
        let total = self.check_count.load(Ordering::Relaxed);
        if total == 0 { return 1.0; }
        let changed = self.change_count.load(Ordering::Relaxed);
        1.0 - (changed as f64 / total as f64)
    }

    /// 缓存命中率 (perf_registry 别名)
    pub fn hit_rate(&self) -> f64 { self.stability_ratio() }
    }

    fn sha256_fingerprint(input: &str) -> String {
        use sha2::{Sha256, Digest};
        format!("{:x}", Sha256::digest(input.as_bytes()))
    }
}

// ═══════════════════════════════════════════════════════════
// 3. Crush: VersionedMap — atomic 版本变更检测
//    避免每次访问都 DeepCopy
// ───────────────────────────────────────────────────────────

pub struct VersionedMap<K, V> {
    data: RwLock<HashMap<K, V>>,
    version: AtomicU64,
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> VersionedMap<K, V> {
    pub fn new() -> Self {
        Self {
            data: RwLock::new(HashMap::new()),
            version: AtomicU64::new(0),
        }
    }

    pub fn insert(&self, key: K, value: V) {
        let mut map = self.data.write().unwrap();
        map.insert(key, value);
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn get(&self, key: &K) -> Option<V> {
        self.data.read().unwrap().get(key).cloned()
    }

    /// Crush 移植: 使用版本号检测变更，避免重复计算
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// 仅当版本变更时克隆整个 map
    pub fn clone_if_changed(&self, last_version: &mut u64) -> Option<HashMap<K, V>> {
        let current = self.version();
        if current == *last_version {
            return None;
        }
        *last_version = current;
        let map = self.data.read().unwrap();
        Some(map.clone())
    }

    pub fn len(&self) -> usize {
        self.data.read().unwrap().len()
    }
}

// ═══════════════════════════════════════════════════════════
// 4. DeepSeek-TUI: spawn_supervised — panic 安全任务
//    每个 tokio::spawn 包裹 catch_unwind
// ───────────────────────────────────────────────────────────

use tokio::task::JoinHandle;

/// Panic-safe supervised task spawn (DeepSeek-TUI 移植)
pub fn spawn_supervised<F>(name: &str, location: &str, future: F) -> JoinHandle<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let name = name.to_string();
    let location = location.to_string();
    tokio::spawn(async move {
        let result = std::panic::AssertUnwindSafe(future).catch_unwind().await;
        if let Err(e) = result {
            let msg = if let Some(s) = e.downcast_ref::<String>() {
                s.clone()
            } else if let Some(s) = e.downcast_ref::<&str>() {
                s.to_string()
            } else {
                "unknown panic".to_string()
            };
            tracing::error!(
                task = %name,
                location = %location,
                panic = %msg,
                "Supervised task panicked"
            );
        }
    })
}

/// CPU 密集型任务的 panic 安全版本
pub fn spawn_blocking_supervised<F>(name: &str, f: F) -> JoinHandle<()>
where
    F: FnOnce() + Send + 'static,
{
    let name = name.to_string();
    tokio::task::spawn_blocking(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        if let Err(e) = result {
            let msg = if let Some(s) = e.downcast_ref::<String>() {
                s.clone()
            } else if let Some(s) = e.downcast_ref::<&str>() {
                s.to_string()
            } else {
                "unknown panic".to_string()
            };
            tracing::error!(task = %name, panic = %msg, "Blocking task panicked");
        }
    })
}

// ═══════════════════════════════════════════════════════════
// 5. Crush: 非阻塞事件发布 — channel 满时跳过
//    防止慢消费者阻塞整个系统
// ───────────────────────────────────────────────────────────

use tokio::sync::broadcast;

const EVENT_BUFFER_SIZE: usize = 64; // Crush 原版: bufferSize = 64

pub struct NonBlockingPublisher<T: Clone + Send + 'static> {
    sender: broadcast::Sender<T>,
    dropped: AtomicU64,
}

impl<T: Clone + Send + 'static> NonBlockingPublisher<T> {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(EVENT_BUFFER_SIZE);
        Self { sender, dropped: AtomicU64::new(0) }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<T> {
        self.sender.subscribe()
    }

    /// Crush 移植: 非阻塞发送 — 慢 consumer 满时跳过 (不阻塞 Publisher)
    pub fn publish(&self, event: T) {
        match self.sender.send(event) {
            Ok(_) => {}
            Err(_) => { self.dropped.fetch_add(1, Ordering::Relaxed); }
        }
    }

    pub fn receiver_count(&self) -> usize {
        self.sender.receiver_count()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

// ═══════════════════════════════════════════════════════════
// 6. DeepSeek-TUI: TranscriptCache — revision 失效
//    用于终端渲染的换行缓存
// ───────────────────────────────────────────────────────────

pub struct RevisionCache<K: Eq + std::hash::Hash, V> {
    entries: HashMap<K, (u64, V)>,
    order: VecDeque<K>,
    max_entries: usize,
    revisions: HashMap<K, u64>,
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> RevisionCache<K, V> {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_entries,
            revisions: HashMap::new(),
        }
    }

    /// DeepSeek-TUI 移植: 基于 revision 检查有效性
    pub fn get_or_refresh(&mut self, key: K, revision: u64, compute: impl FnOnce() -> V) -> &V {
        let current = self.revisions.get(&key).copied().unwrap_or(0);
        if current == revision {
            if self.entries.contains_key(&key) {
                self.entries.get(&key).unwrap(); // refresh access (no-op for order)
                return &self.entries.get(&key).unwrap().1;
            }
        }

        // 逐出
        while self.order.len() >= self.max_entries {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
                self.revisions.remove(&old);
            }
        }

        let val = compute();
        self.revisions.insert(key.clone(), revision);
        self.order.push_back(key.clone());
        self.entries.entry(key).or_insert((revision, val)).0
    }

    pub fn invalidate(&mut self, key: &K) {
        self.entries.remove(key);
        self.revisions.remove(key);
        self.order.retain(|k| k != key);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.revisions.clear();
        self.order.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dual_constraint_cache() {
        let mut c = DualConstraintCache::<String>::new(3, 100);
        c.insert("a".into(), "hello".into(), 30);
        c.insert("b".into(), "world".into(), 30);
        c.insert("c".into(), "foo".into(), 30);
        c.insert("d".into(), "bar".into(), 30); // should evict a
        assert!(c.get("a").is_none());
        assert!(c.get("d").is_some());
    }

    #[test]
    fn test_prefix_stability() {
        let mut ps = PrefixStabilityManager::new();
        assert!(ps.check_and_update("sys1", "tools1"));
        assert!(!ps.check_and_update("sys1", "tools1")); // no change
        assert_eq!(ps.stability_ratio(), 0.5); // 1 changed out of 2 checks
    }

    #[test]
    fn test_versioned_map_change_detection() {
        let vm = VersionedMap::<String, i32>::new();
        vm.insert("a".into(), 1);
        let mut last = 0u64;
        let first = vm.clone_if_changed(&mut last);
        assert!(first.is_some());
        let second = vm.clone_if_changed(&mut last);
        assert!(second.is_none()); // no change
    }

    #[test]
    fn test_revision_cache() {
        let mut rc = RevisionCache::<String, String>::new(2);
        let val = rc.get_or_refresh("k".into(), 1, || "v1".into());
        assert_eq!(val, &"v1");
        let val2 = rc.get_or_refresh("k".into(), 1, || "should_not_compute".into());
        assert_eq!(val2, &"v1"); // revision unchanged, cache hit
    }
}
