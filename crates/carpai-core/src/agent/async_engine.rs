//! Persistent Async Agent Engine — background task queue with disk persistence
//!
//! DeepSeek-TUI's async engine lets agents keep working across restarts.
//! Tasks are persisted to disk, picked up on next launch, and executed
//! in parallel with configurable concurrency.
//!
//! ## Benefits
//!
//! - Survives crashes: tasks in queue persist to disk
//! - Parallel execution: configurable max_concurrent
//! - Priority ordering: tasks sorted by priority
//! - Status tracking: pending/running/completed/failed
//! - Retry with backoff: failed tasks retry with exponential backoff

use std::collections::BinaryHeap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore};
use tracing::{info, warn};

/// A background task
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BackgroundTask {
    pub id: String,
    pub description: String,
    pub priority: TaskPriority,
    pub status: TaskStatus,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    pub retry_count: u32,
    pub max_retries: u32,
    pub backoff_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum TaskPriority {
    Low = 0,
    Normal = 1,
    High = 2,
    Critical = 3,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TaskStatus {
    Pending,
    Running,
    Completed,
    Failed(String),
}

/// Persistent async agent engine
pub struct AsyncAgentEngine {
    /// Task queue (priority heap)
    queue: Arc<Mutex<BinaryHeap<PrioritizedTask>>>,
    /// Concurrency limiter
    semaphore: Arc<Semaphore>,
    /// Disk persistence path
    storage_path: PathBuf,
    /// Total tasks submitted
    total_submitted: std::sync::atomic::AtomicU64,
    /// Total tasks completed
    total_completed: std::sync::atomic::AtomicU64,
}

#[derive(Eq)]
struct PrioritizedTask {
    task: BackgroundTask,
}

impl Ord for PrioritizedTask {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.task.priority.cmp(&other.task.priority)
            .then(other.task.created_at.cmp(&self.task.created_at))
    }
}

impl PartialOrd for PrioritizedTask {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for PrioritizedTask {
    fn eq(&self, other: &Self) -> bool {
        self.task.id == other.task.id
    }
}

impl AsyncAgentEngine {
    pub fn new(max_concurrent: usize, storage_path: PathBuf) -> Self {
        // Load persisted tasks
        let queue = Self::load_from_disk(&storage_path);

        Self {
            queue: Arc::new(Mutex::new(queue)),
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            storage_path,
            total_submitted: std::sync::atomic::AtomicU64::new(0),
            total_completed: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Submit a task to the background queue
    pub async fn submit(&self, description: &str, priority: TaskPriority) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let task = BackgroundTask {
            id: id.clone(),
            description: description.to_string(),
            priority,
            status: TaskStatus::Pending,
            created_at: chrono::Utc::now(),
            started_at: None,
            retry_count: 0,
            max_retries: 3,
            backoff_ms: 1000,
        };

        let mut queue = self.queue.lock().await;
        queue.push(PrioritizedTask { task });
        self.total_submitted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        // Auto-save on submit
        let _ = self.save_to_disk(&*queue);

        info!(task_id = %id, priority = ?priority, "Task submitted");
        id
    }

    /// Pick the next task and execute it
    pub async fn execute_next<F, Fut>(&self, executor: F)
    where
        F: Fn(BackgroundTask) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(), String>> + Send,
    {
        let task = {
            let mut queue = self.queue.lock().await;
            queue.pop()
        };

        if let Some(mut pt) = task {
            let _permit = self.semaphore.acquire().await;
            pt.task.status = TaskStatus::Running;
            pt.task.started_at = Some(chrono::Utc::now());

            let result = executor(pt.task.clone()).await;
            let mut queue = self.queue.lock().await;

            match result {
                Ok(()) => {
                    info!(task_id = %pt.task.id, "Task completed");
                    self.total_completed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Err(e) => {
                    warn!(task_id = %pt.task.id, error = %e, "Task failed");
                    if pt.task.retry_count < pt.task.max_retries {
                        let mut task = pt.task.clone();
                        task.retry_count += 1;
                        task.backoff_ms *= 2; // exponential backoff
                        task.status = TaskStatus::Pending;
                        queue.push(PrioritizedTask { task });
                        info!(task_id = %pt.task.id, retry = pt.task.retry_count + 1, "Task requeued");
                    }
                }
            }
            let _ = self.save_to_disk(&*queue);
        }
    }

    /// Get engine statistics
    pub fn stats(&self) -> EngineStats {
        EngineStats {
            total_submitted: self.total_submitted.load(std::sync::atomic::Ordering::Relaxed),
            total_completed: self.total_completed.load(std::sync::atomic::Ordering::Relaxed),
            max_concurrent: self.semaphore.available_permits(),
        }
    }

    // === Persistence ===

    fn save_to_disk(&self, queue: &BinaryHeap<PrioritizedTask>) -> Result<(), String> {
        let tasks: Vec<&BackgroundTask> = queue.iter().map(|pt| &pt.task).collect();
        let json = serde_json::to_string(&tasks).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(self.storage_path.parent().unwrap_or(&self.storage_path))
            .map_err(|e| e.to_string())?;
        std::fs::write(&self.storage_path, json).map_err(|e| e.to_string())
    }

    fn load_from_disk(path: &PathBuf) -> BinaryHeap<PrioritizedTask> {
        let mut heap = BinaryHeap::new();
        if let Ok(data) = std::fs::read_to_string(path) {
            if let Ok(tasks) = serde_json::from_str::<Vec<BackgroundTask>>(&data) {
                for task in tasks {
                    heap.push(PrioritizedTask { task });
                }
            }
        }
        heap
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EngineStats {
    pub total_submitted: u64,
    pub total_completed: u64,
    pub max_concurrent: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_submit_and_execute() {
        let dir = tempdir().unwrap();
        let engine = AsyncAgentEngine::new(2, dir.path().join("tasks.json"));

        let id = engine.submit("test task", TaskPriority::High).await;
        assert!(!id.is_empty());

        engine.execute_next(|task| async move {
            assert_eq!(task.priority, TaskPriority::High);
            Ok(())
        }).await;

        let stats = engine.stats();
        assert_eq!(stats.total_submitted, 1);
    }

    #[tokio::test]
    async fn test_persistence_across_restarts() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("tasks.json");

        // Submit and persist
        {
            let engine = AsyncAgentEngine::new(2, path.clone());
            engine.submit("survive restart", TaskPriority::Critical).await;
        }
        // Recreate engine — should load persisted tasks
        {
            let engine = AsyncAgentEngine::new(2, path.clone());
            let stats = engine.stats();
            assert!(stats.total_submitted >= 1);
        }
    }
}
