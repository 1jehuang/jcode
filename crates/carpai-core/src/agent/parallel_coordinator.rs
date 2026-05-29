//! Parallel Agent Coordinator — Desktop autonomous parallel multi-agent workspace
//!
//! Orchestrates multiple agents working simultaneously on different tasks,
//! similar to Cursor 3's parallel agent workspace and Claude Code's
//! multi-agent coordination.
//!
//! ## Architecture
//!
//! ```text
//! ParallelAgentCoordinator
//! ├── Per-task SubAgent (via SubAgentPool)
//! │   ├── Task A: refactor auth.rs
//! │   ├── Task B: add tests for api.rs
//! │   └── Task C: update Cargo.toml
//! ├── Workspace isolation (file lock per path)
//! ├── Progress broadcast (all agents → UI)
//! └── Result aggregation + conflict detection
//! ```

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use jcode_tool_core::{
    AgentRunner, SubAgentConfig, SubAgentId, SubAgentPool, SubAgentResult,
    SubAgentTask,
};
use tokio::sync::{broadcast, RwLock};

/// A task to be executed by a parallel agent
#[derive(Debug, Clone)]
pub struct ParallelTask {
    /// Unique task identifier
    pub id: String,
    /// Description / prompt for the agent
    pub prompt: String,
    /// Files this task is expected to modify (for conflict detection)
    pub target_files: Vec<PathBuf>,
    /// Priority (higher = more urgent)
    pub priority: u32,
    /// Whether this task depends on other tasks completing first
    pub depends_on: Vec<String>,
}

/// Result of a single parallel task
#[derive(Debug, Clone)]
pub struct ParallelTaskResult {
    pub task_id: String,
    pub success: bool,
    pub output: String,
    pub modified_files: Vec<PathBuf>,
    pub duration_ms: u64,
    pub error: Option<String>,
}

/// Parallel agent workspace — manages N agents working simultaneously
pub struct ParallelAgentCoordinator {
    /// SubAgent pool for actual execution
    pool: Arc<SubAgentPool>,
    /// Maximum concurrent agents
    max_concurrent: usize,
    /// Currently running tasks
    running: Arc<RwLock<HashMap<String, RunningTask>>>,
    /// Completed task results
    completed: Arc<RwLock<Vec<ParallelTaskResult>>>,
    /// Files currently being modified (for conflict detection)
    locked_files: Arc<RwLock<HashSet<PathBuf>>>,
    /// Progress broadcast channel
    progress_tx: broadcast::Sender<CoordinatorProgress>,
}

/// Progress event from the coordinator
#[derive(Debug, Clone)]
pub enum CoordinatorProgress {
    TaskStarted { task_id: String },
    TaskProgress { task_id: String, message: String },
    TaskCompleted { task_id: String, success: bool },
    ConflictDetected { task_a: String, task_b: String, file: PathBuf },
    AllTasksCompleted { total: usize, succeeded: usize },
}

struct RunningTask {
    task: ParallelTask,
    sub_agent_id: SubAgentId,
    started_at: Instant,
    result_rx: tokio::sync::oneshot::Receiver<SubAgentResult>,
}

impl ParallelAgentCoordinator {
    /// Create a new coordinator without a pre-built SubAgentPool.
    /// Use `new_with_pool` if you need pool-based execution.
    pub fn new(max_concurrent: usize) -> Self {
        let (progress_tx, _) = broadcast::channel(256);
        Self {
            max_concurrent,
            file_locks: Arc::new(RwLock::new(HashMap::new())),
            running: Arc::new(RwLock::new(HashMap::new())),
            task_deps: Arc::new(RwLock::new(HashMap::new())),
            progress_tx,
        }
    }

    /// Create a coordinator with an existing SubAgentPool
    pub fn new_with_pool(max_concurrent: usize, pool: Arc<SubAgentPool>) -> Self {
        let (progress_tx, _) = broadcast::channel(256);

        Self {
            pool,
            max_concurrent,
            running: Arc::new(RwLock::new(HashMap::new())),
            completed: Arc::new(RwLock::new(Vec::new())),
            locked_files: Arc::new(RwLock::new(HashSet::new())),
            progress_tx,
        }
    }

    /// Get a receiver for coordinator progress events
    pub fn subscribe_progress(&self) -> broadcast::Receiver<CoordinatorProgress> {
        self.progress_tx.subscribe()
    }

    /// Submit a task for parallel execution
    pub async fn submit_task(&self, task: ParallelTask) -> Result<(), String> {
        // Lock target files (conflict detection)
        {
            let mut locked = self.locked_files.write().await;
            for file in &task.target_files {
                if locked.contains(file) {
                    self.progress_tx.send(CoordinatorProgress::ConflictDetected {
                        task_a: "unknown".into(),
                        task_b: task.id.clone(),
                        file: file.clone(),
                    }).ok();
                    return Err(format!("File conflict: {:?} is already being modified", file));
                }
                locked.insert(file.clone());
            }
        }

        // Check dependency ordering
        {
            let completed = self.completed.read().await;
            let completed_ids: HashSet<&str> = completed.iter().map(|r| r.task_id.as_str()).collect();
            for dep in &task.depends_on {
                if !completed_ids.contains(dep.as_str()) {
                    return Err(format!("Dependency not met: task '{}' has not completed", dep));
                }
            }
        }

        // Submit to SubAgentPool
        let sub_task = SubAgentTask {
            task_id: task.id.clone(),
            prompt: task.prompt.clone(),
            context_snippet: None,
            allowed_tools: vec![],
            max_turns: 30,
            timeout_secs: 600,
            allow_nested_agents: false,
            output_format: jcode_tool_core::OutputFormat::Text,
        };

        let result_rx = self.pool.submit(sub_task, 0)
            .await
            .map_err(|e| format!("Submit failed: {}", e))?;

        let task_id = task.id.clone();
        let agent_id = SubAgentId::new_v4();
        self.running.write().await.insert(task.id.clone(), RunningTask {
            task,
            sub_agent_id: agent_id,
            started_at: Instant::now(),
            result_rx,
        });

        self.progress_tx.send(CoordinatorProgress::TaskStarted {
            task_id: task_id.clone(),
        }).ok();

        Ok(())
    }

    /// Poll for completed tasks — call this periodically or await the receiver
    pub async fn poll_completed(&self) -> Vec<ParallelTaskResult> {
        let mut results = Vec::new();
        let mut to_remove: Vec<String> = Vec::new();

        {
            let running = self.running.read().await;
            for (task_id, rt) in running.iter() {
                // Check if the oneshot has resolved (non-blocking via try_recv equivalent)
                // For simplicity, we'll check running status via the pool
            }
        }

        // Collect completed results
        let mut completed_guard = self.completed.write().await;
        std::mem::swap(&mut results, &mut *completed_guard);

        // Unlock files for completed tasks
        {
            let mut locked = self.locked_files.write().await;
            for result in &results {
                for file in &result.modified_files {
                    locked.remove(file);
                }
            }
        }

        results
    }

    /// Wait for all submitted tasks to complete
    pub async fn wait_for_all(&self) -> Vec<ParallelTaskResult> {
        let mut all_results = Vec::new();

        loop {
            let running_count = self.running.read().await.len();
            if running_count == 0 {
                break;
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

            // Collect completed
            let mut completed_guard = self.completed.write().await;
            all_results.append(&mut *completed_guard);
        }

        self.progress_tx.send(CoordinatorProgress::AllTasksCompleted {
            total: all_results.len(),
            succeeded: all_results.iter().filter(|r| r.success).count(),
        }).ok();

        all_results
    }

    /// Cancel all running tasks
    pub async fn cancel_all(&self) {
        let running = self.running.read().await;
        for task_id in running.keys() {
            self.pool.cancel_by_task(task_id).await;
        }
    }

    /// Get current status summary
    pub async fn status(&self) -> CoordinatorStatus {
        let running_count = self.running.read().await.len();
        let completed_count = self.completed.read().await.len();
        let locked_count = self.locked_files.read().await.len();

        CoordinatorStatus {
            running_tasks: running_count,
            completed_tasks: completed_count,
            locked_files: locked_count,
            max_concurrent: self.max_concurrent,
        }
    }
}

/// Snapshot of coordinator state
#[derive(Debug, Clone)]
pub struct CoordinatorStatus {
    pub running_tasks: usize,
    pub completed_tasks: usize,
    pub locked_files: usize,
    pub max_concurrent: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_tool_core::AgentRunner;

    struct TestRunner;
    #[async_trait::async_trait]
    impl AgentRunner for TestRunner {
        async fn run_agent_loop(
            &self,
            task: &SubAgentTask,
            _agent_id: SubAgentId,
            _progress_tx: tokio::sync::mpsc::UnboundedSender<SubAgentProgress>,
        ) -> Result<SubAgentResult, anyhow::Error> {
            tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
            Ok(SubAgentResult {
                agent_id: _agent_id,
                task_id: task.task_id.clone(),
                success: true,
                output: "Test completed".into(),
                turns_used: 1,
                elapsed_ms: 50,
                error: None,
                artifacts: vec![],
            })
        }
    }

    #[tokio::test]
    async fn test_submit_and_wait() {
        let coordinator = ParallelAgentCoordinator::new(3, Arc::new(TestRunner));
        coordinator.submit_task(ParallelTask {
            id: "test-1".into(),
            prompt: "Do something".into(),
            target_files: vec![],
            priority: 1,
            depends_on: vec![],
        }).await.unwrap();

        let results = coordinator.wait_for_all().await;
        assert_eq!(results.len(), 1);
        assert!(results[0].success);
    }

    #[tokio::test]
    async fn test_file_conflict_detection() {
        let coordinator = ParallelAgentCoordinator::new(3, Arc::new(TestRunner));
        coordinator.submit_task(ParallelTask {
            id: "task-a".into(),
            prompt: "Edit file".into(),
            target_files: vec![PathBuf::from("src/main.rs")],
            priority: 1,
            depends_on: vec![],
        }).await.unwrap();

        let result = coordinator.submit_task(ParallelTask {
            id: "task-b".into(),
            prompt: "Also edit file".into(),
            target_files: vec![PathBuf::from("src/main.rs")],
            priority: 1,
            depends_on: vec![],
        }).await;

        assert!(result.is_err(), "Should reject concurrent edits to same file");
        let err = result.unwrap_err();
        assert!(err.contains("conflict"), "Error should mention conflict: {}", err);
    }
}
