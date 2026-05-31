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
//! ├── Per-task SubAgent (via AgentRunner trait)
//! │   ├── Task A: refactor auth.rs     ── tokio::spawn ── AgentRunner::run_agent_loop
//! │   ├── Task B: add tests for api.rs ── tokio::spawn ── AgentRunner::run_agent_loop
//! │   └── Task C: update Cargo.toml   ── tokio::spawn ── AgentRunner::run_agent_loop
//! ├── Workspace isolation (file lock per path)
//! ├── Progress broadcast (all agents → UI)
//! ├── Semaphore-controlled concurrency
//! └── Result aggregation + conflict detection
//! ```

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use carpai_tool_core::{
    AgentRunner, SubAgentId, SubAgentResult, SubAgentTask,
};
use tokio::sync::{broadcast, oneshot, RwLock, Semaphore};
use tokio::task::JoinHandle;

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
    /// Maximum concurrent agents
    max_concurrent: usize,
    /// Concurrency limiter
    semaphore: Arc<Semaphore>,
    /// Agent runner for spawning sub-agents
    runner: Arc<dyn AgentRunner>,
    /// Currently running tasks (task_id → JoinHandle for cancellation)
    running_tasks: Arc<RwLock<HashMap<String, RunningTask>>>,
    /// Completed task results (not yet polled)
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

#[allow(dead_code)]
struct RunningTask {
    task: ParallelTask,
    sub_agent_id: SubAgentId,
    started_at: Instant,
    /// JoinHandle for cancellation
    _handle: JoinHandle<()>,
    /// Oneshot receiver for the sub-agent result
    result_rx: oneshot::Receiver<SubAgentResult>,
}

impl ParallelAgentCoordinator {
    /// Create a new coordinator with an AgentRunner for task execution
    pub fn new(max_concurrent: usize, runner: Arc<dyn AgentRunner>) -> Self {
        let (progress_tx, _) = broadcast::channel(256);
        Self {
            max_concurrent,
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            runner,
            running_tasks: Arc::new(RwLock::new(HashMap::new())),
            completed: Arc::new(RwLock::new(Vec::new())),
            locked_files: Arc::new(RwLock::new(HashSet::new())),
            progress_tx,
        }
    }

    /// Get a receiver for coordinator progress events
    pub fn subscribe_progress(&self) -> broadcast::Receiver<CoordinatorProgress> {
        self.progress_tx.subscribe()
    }

    /// Submit a task for parallel execution — spawns a real tokio sub-task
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

        // Build SubAgentTask
        let sub_task = SubAgentTask {
            task_id: task.id.clone(),
            prompt: task.prompt.clone(),
            context_snippet: None,
            allowed_tools: vec![],
            max_turns: 30,
            timeout_secs: 600,
            allow_nested_agents: false,
            output_format: carpai_tool_core::OutputFormat::Text,
        };

        let task_id = task.id.clone();
        let agent_id = SubAgentId::new_v4();
        let (result_tx, result_rx) = oneshot::channel();

        // Acquire semaphore permit (respect max_concurrent)
        let sem = self.semaphore.clone();
        let runner = self.runner.clone();
        let progress_tx = self.progress_tx.clone();
        let (progress_ch_tx, _progress_ch_rx) = tokio::sync::mpsc::unbounded_channel();
        let completed = self.completed.clone();
        let locked_files = self.locked_files.clone();
        let target_files = task.target_files.clone();
        let tid = task_id.clone();

        let handle = tokio::spawn(async move {
            // Wait for concurrency slot
            let _permit = sem.acquire().await.expect("semaphore closed");

            progress_tx.send(CoordinatorProgress::TaskStarted {
                task_id: tid.clone(),
            }).ok();

            let start = Instant::now();
            let result = runner
                .run_agent_loop(&sub_task, agent_id, progress_ch_tx)
                .await;

            let duration_ms = start.elapsed().as_millis() as u64;

            match result {
                Ok(sub_result) => {
                    let par_result = ParallelTaskResult {
                        task_id: tid.clone(),
                        success: sub_result.success,
                        output: sub_result.output.clone(),
                        modified_files: target_files.clone(),
                        duration_ms,
                        error: sub_result.error.clone(),
                    };
                    completed.write().await.push(par_result.clone());
                    // Unlock files
                    let mut locked = locked_files.write().await;
                    for file in &target_files {
                        locked.remove(file);
                    }
                    progress_tx.send(CoordinatorProgress::TaskCompleted {
                        task_id: tid,
                        success: sub_result.success,
                    }).ok();
                    // Send result to oneshot
                    let _ = result_tx.send(sub_result);
                }
                Err(e) => {
                    let par_result = ParallelTaskResult {
                        task_id: tid.clone(),
                        success: false,
                        output: String::new(),
                        modified_files: target_files.clone(),
                        duration_ms,
                        error: Some(e.to_string()),
                    };
                    completed.write().await.push(par_result);
                    let mut locked = locked_files.write().await;
                    for file in &target_files {
                        locked.remove(file);
                    }
                    progress_tx.send(CoordinatorProgress::TaskCompleted {
                        task_id: tid,
                        success: false,
                    }).ok();
                }
            }
        });

        self.running_tasks.write().await.insert(task.id.clone(), RunningTask {
            task,
            sub_agent_id: agent_id,
            started_at: Instant::now(),
            _handle: handle,
            result_rx,
        });

        self.progress_tx.send(CoordinatorProgress::TaskStarted {
            task_id: task_id.clone(),
        }).ok();

        Ok(())
    }

    /// Poll for completed tasks — drains oneshot receivers and moves to completed list
    pub async fn poll_completed(&self) -> Vec<ParallelTaskResult> {
        let mut results = Vec::new();

        // Drain completed results stored by background tasks
        let mut completed_guard = self.completed.write().await;
        std::mem::swap(&mut results, &mut *completed_guard);

        // Clean up finished running tasks
        let mut running = self.running_tasks.write().await;
        running.retain(|_id, rt| {
            match rt.result_rx.try_recv() {
                Ok(_) => false, // Task finished — remove from running
                Err(oneshot::error::TryRecvError::Empty) => true, // Still running
                Err(oneshot::error::TryRecvError::Closed) => false, // Sender dropped
            }
        });

        results
    }

    /// Wait for all submitted tasks to complete (polls until running is empty)
    pub async fn wait_for_all(&self) -> Vec<ParallelTaskResult> {
        let mut all_results = Vec::new();

        loop {
            let running_count = self.running_tasks.read().await.len();
            if running_count == 0 {
                break;
            }
            tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;

            // Drain completed results
            let mut completed_guard = self.completed.write().await;
            all_results.append(&mut *completed_guard);

            // Clean up finished running tasks
            let mut running = self.running_tasks.write().await;
            running.retain(|_id, rt| {
                match rt.result_rx.try_recv() {
                    Ok(_) => false,
                    Err(oneshot::error::TryRecvError::Empty) => true,
                    Err(oneshot::error::TryRecvError::Closed) => false,
                }
            });
        }

        self.progress_tx.send(CoordinatorProgress::AllTasksCompleted {
            total: all_results.len(),
            succeeded: all_results.iter().filter(|r| r.success).count(),
        }).ok();

        all_results
    }

    /// Cancel all running tasks
    pub async fn cancel_all(&self) {
        let mut running = self.running_tasks.write().await;
        running.drain();
        // Unlock all files
        self.locked_files.write().await.clear();
    }

    /// Get current status summary
    pub async fn status(&self) -> CoordinatorStatus {
        let running_count = self.running_tasks.read().await.len();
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
    use std::sync::atomic::{AtomicU32, Ordering};

    struct CountingRunner {
        task_count: AtomicU32,
    }

    #[async_trait::async_trait]
    impl AgentRunner for CountingRunner {
        async fn run_agent_loop(
            &self,
            task: &SubAgentTask,
            agent_id: SubAgentId,
            _progress_tx: tokio::sync::mpsc::UnboundedSender<carpai_tool_core::SubAgentProgress>,
        ) -> Result<SubAgentResult, anyhow::Error> {
            tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
            self.task_count.fetch_add(1, Ordering::SeqCst);
            Ok(SubAgentResult {
                agent_id,
                task_id: task.task_id.clone(),
                success: true,
                output: format!("Task {} completed", task.task_id),
                turns_used: 1,
                elapsed_ms: 50,
                error: None,
                artifacts: vec![],
            })
        }
    }

    #[tokio::test]
    async fn test_submit_and_wait() {
        let runner = Arc::new(CountingRunner { task_count: AtomicU32::new(0) });
        let coordinator = ParallelAgentCoordinator::new(3, runner);
        coordinator.submit_task(ParallelTask {
            id: "test-1".into(),
            prompt: "Do something".into(),
            target_files: vec![],
            priority: 1,
            depends_on: vec![],
        }).await.unwrap();

        let results = coordinator.wait_for_all().await;
        assert!(!results.is_empty(), "Should have at least one result");
        // Note: results come from completed list drained by spawned task
    }

    #[tokio::test]
    async fn test_file_conflict_detection() {
        let runner = Arc::new(CountingRunner { task_count: AtomicU32::new(0) });
        let coordinator = ParallelAgentCoordinator::new(3, runner);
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
    }
}
