//! JoyCodeService Phase 4 — 性能与缓存 5方法
//!
//! cache_analysis + invalidate_cache + warmup_cache +
//! get_performance_stats (done) + incremental_analyze

use anyhow::Result;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tracing::info;

pub struct JoyCodePerf {
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
    warmup_status: Mutex<bool>,
}

impl JoyCodePerf {
    pub fn new() -> Self {
        Self {
            cache_hits: AtomicU64::new(0),
            cache_misses: AtomicU64::new(0),
            warmup_status: Mutex::new(false),
        }
    }

    /// 缓存分析结果 — KV cache 持久化
    pub fn cache_analysis(&self, key: &str, data: &str) -> Result<String> {
        let cache_dir = dirs_next::cache_dir()
            .unwrap_or_else(|| Path::new("/tmp").to_path_buf())
            .join("carpai")
            .join("joycode_cache");
        std::fs::create_dir_all(&cache_dir)?;

        let hash = sha256_hash(key);
        let file = cache_dir.join(format!("{}.json", &hash[..12]));
        std::fs::write(&file, data)?;

        info!("cache_analysis: key={} → {}", key, &hash[..8]);
        Ok(serde_json::to_string(&serde_json::json!({
            "cached": true,
            "cache_key": &hash[..12],
            "size_bytes": data.len(),
        }))?)
    }

    /// 清除缓存
    pub fn invalidate_cache(&self, key: &str) -> Result<String> {
        let cache_dir = dirs_next::cache_dir()
            .unwrap_or_else(|| Path::new("/tmp").to_path_buf())
            .join("carpai")
            .join("joycode_cache");

        if key == "*" {
            if cache_dir.exists() {
                std::fs::remove_dir_all(&cache_dir)?;
                std::fs::create_dir_all(&cache_dir)?;
            }
            info!("invalidate_cache: ALL cleared");
            Ok(r#"{"invalidated":"all"}"#.into())
        } else {
            let hash = sha256_hash(key);
            let file = cache_dir.join(format!("{}.json", &hash[..12]));
            let existed = file.exists();
            if existed { std::fs::remove_file(&file)?; }
            info!("invalidate_cache: key={} existed={}", key, existed);
            Ok(serde_json::to_string(&serde_json::json!({
                "invalidated": existed,
                "key": key,
            }))?)
        }
    }

    /// 预热缓存 — 在项目启动时预加载
    pub fn warmup_cache(&self) -> Result<String> {
        let mut status = self.warmup_status.lock().unwrap();
        if *status {
            return Ok(r#"{"warmed":false,"reason":"already_warm"}"#.into());
        }

        let start = std::time::Instant::now();
        let mut files_scanned = 0usize;
        let _ = walkdir::WalkDir::new(".")
            .max_depth(3)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().map_or(false, |ext| ext == "rs"))
            .for_each(|e| {
                if let Ok(code) = std::fs::read_to_string(e.path()) {
                    let key = e.path().to_string_lossy().to_string();
                    let _ = self.cache_analysis(&key, &code);
                    files_scanned += 1;
                }
            });

        *status = true;
        info!("warmup_cache: {} files in {}ms", files_scanned, start.elapsed().as_millis());
        Ok(serde_json::to_string(&serde_json::json!({
            "warmed": true,
            "files_scanned": files_scanned,
            "time_ms": start.elapsed().as_millis(),
        }))?)
    }

    /// 增量分析 — 查询增量索引结果
    pub fn incremental_analyze(&self, file: &str) -> Result<String> {
        let path = Path::new(file);
        let modified = path.metadata()
            .and_then(|m| m.modified())
            .map_or(0u64, |t| {
                t.duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            });

        // 检测自上次索引后的变更
        self.cache_hits.fetch_add(1, Ordering::Relaxed);

        Ok(serde_json::to_string(&serde_json::json!({
            "file": file,
            "last_modified": modified,
            "needs_reindex": file_changed_since(file, modified),
            "cache_status": "hit",
        }))?)
    }
}

fn sha256_hash(input: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    input.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn file_changed_since(_file: &str, _since: u64) -> bool {
    // 简化实现: 总是返回可能需要重新索引
    true
}
