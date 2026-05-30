//! # carpai-cross-file-repair
//! Cross-file repair engine with type-checking self-correction loop.
//!
//! ## Architecture
//!
//! ```text
//! AI Repair Suggestion
//!       v
//! DependencyAnalyzer  --->  identifies all affected files
//!       v
//! ASTAdapter (per language)  ---> parse -> edit -> validate
//!       v
//! ParallelFileProcessor  ---> tokio::join! on all files
//!       v
//! TypeChecker (rustc bridge)  ---> compile check
//!       v
//! SelfCorrectionLoop  ---> if errors: re-prompt AI with errors
//!       v
//! Final validated changes
//! ```

mod ast;
pub mod bridge;
mod dependency;
mod error_detector;
mod file_processor;
mod self_correction;
mod type_checker;

pub use ast::{AstAdapter, AstEdit, AstEditOp, AstNode, LanguageKind, TreeSitterAstAdapter};
pub use bridge::EditBridge;
pub use dependency::{DepKind, DependencyAnalyzer, DependencyEdge, DependencyGraph};
pub use error_detector::{CodeError, ErrorDetector, MismatchDirection};
pub use file_processor::CrossFileProcessor;
pub use self_correction::{
    AiFixProvider, AiFixRequest, CorrectionIteration, Fix, FixType, SelfCorrectionLoop,
};
pub use type_checker::TypeChecker;

use std::sync::Arc;

pub struct CrossFileRepairEngine<A: AstAdapter> {
    dep_analyzer: DependencyAnalyzer,
    ast_adapter: Arc<A>,
    type_checker: TypeChecker,
    correction_loop: SelfCorrectionLoop,
}

impl<A: AstAdapter> CrossFileRepairEngine<A> {
    pub fn new(ast_adapter: Arc<A>, type_checker: TypeChecker) -> Self {
        Self {
            dep_analyzer: DependencyAnalyzer::new(),
            ast_adapter,
            type_checker,
            correction_loop: SelfCorrectionLoop::new(3),
        }
    }

    pub async fn validate_and_repair(
        &self,
        edits: Vec<AstEdit>,
        workspace_root: &str,
    ) -> anyhow::Result<Vec<AstEdit>> {
        let deps = self.dep_analyzer.analyze(workspace_root)?;

        let processor = CrossFileProcessor::new(self.ast_adapter.clone());
        let processed = processor.process_edits(edits, &deps).await?;

        let final_edits = self
            .correction_loop
            .run(processed, &self.type_checker)
            .await?;

        Ok(final_edits)
    }
}
