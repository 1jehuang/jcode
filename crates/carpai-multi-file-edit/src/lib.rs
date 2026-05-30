//! # carpai-multi-file-edit
//! Composer-style multi-file atomic edit engine.
//!
//! ## Architecture
//!
//! ```text
//! Plan (carpai-plan) -> FileSetAnalyzer -> FileEditPlanner
//!                                         v
//!                                ParallelASTProcessor  <- tokio::join!
//!                                         v
//!                                   DiffGenerator     <- similar crate
//!                                         v
//!                                   AtomicCommit
//! ```
//!
//! ## Core Flow
//! 1. Accept a Plan from carpai-plan (multi-step, cross-file)
//! 2. Decompose into individual file operations
//! 3. Process files in parallel using tokio::join! — parse AST, compute diffs
//! 4. Merge results into a single unified diff
//! 5. Optionally apply as an atomic commit

mod atomic_commit;
mod diff_merge;
mod edit_planner;
mod file_set;
mod parallel_processor;

pub use atomic_commit::{AtomicCommit, CommitResult};
pub use diff_merge::{merge_diffs, UnifiedDiff};
pub use edit_planner::{FileEditPlanner, PlannedEdit};
pub use file_set::{FileEditOp, FileOperation, FileSet};
pub use parallel_processor::{ParallelASTProcessor, ProcessedFile};

/// Composer-style multi-file atomic refactor engine.
pub struct MultiFileEngine {
    planner: FileEditPlanner,
    processor: ParallelASTProcessor,
}

impl MultiFileEngine {
    pub fn new() -> Self {
        Self {
            planner: FileEditPlanner::new(),
            processor: ParallelASTProcessor::new(),
        }
    }

    /// Execute a multi-file edit plan atomically.
    /// 1. Plans are decomposed into file operations
    /// 2. All files are parsed in parallel via tokio::join!
    /// 3. Diffs are computed and merged into a unified result
    pub async fn execute_atomic(&self, files: Vec<FileSet>) -> anyhow::Result<CommitResult> {
        let edits = self.planner.plan(&files)?;
        let processed = self.processor.process_parallel(&edits).await?;
        let unified = merge_diffs(&processed);
        Ok(CommitResult::new(unified, processed))
    }
}

impl Default for MultiFileEngine {
    fn default() -> Self {
        Self::new()
    }
}
