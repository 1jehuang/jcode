//! Stub: REST LLM Inference Router
//! Bridge to root crate's full implementation — Phase 1D will merge.

/// AI coding completion router with fallback
pub struct InferenceRouter {
    local_models: Vec<String>,
    cloud_model: String,
}

impl InferenceRouter {
    pub fn new(local_models: Vec<String>, cloud_model: &str) -> Self {
        Self { local_models, cloud_model: cloud_model.to_string() }
    }

    /// Chat completion via local or cloud LLM
    pub async fn chat_completion(&self, _prompt: &str, _system: &str) -> Result<String, String> {
        Ok(format!(
            "[STUB] chat_completion: local={:?}, cloud={}",
            self.local_models, self.cloud_model
        ))
    }
}
