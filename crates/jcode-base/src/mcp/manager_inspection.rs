//! Session-local inspection and user-driven reload.
use super::*;

impl McpManager {
    pub fn project_dir(&self) -> Option<&std::path::Path> {
        self.project_dir.as_deref()
    }

    /// Current project-file provenance, including commands awaiting approval.
    pub fn project_sources(&self) -> HashMap<String, String> {
        let Some(project) = self.project_dir.as_deref() else {
            return HashMap::new();
        };
        McpConfig::load_project_locals(project).sources
    }

    pub async fn last_errors(&self) -> HashMap<String, String> {
        self.connection_errors.read().await.clone()
    }

    /// Refresh only this session; another session's pooled processes stay alive.
    pub async fn reload_session(&mut self) -> Result<(usize, Vec<(String, String)>)> {
        self.disconnect_all().await;
        (self.config, self.project_approval) =
            McpConfig::load_for_dir_with_project_approval(self.project_dir.as_deref());
        self.connection_errors.write().await.clear();
        self.connect_all().await
    }

    pub fn project_approval_is_current(&self, server: &str) -> bool {
        self.check_project_approval(server).is_ok()
    }
}
