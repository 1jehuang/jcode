use anyhow::Result;
use std::path::Path;

use super::{RepoManifest, memory_already_sent};

/// Project memory can be megabytes and rarely changes between moves. The
/// receiver never overwrites existing memory, so ship it only when it changed
/// since the last move to here. The marker knows only the host name: a rebuilt
/// host shares no history with this checkout and needs the memory again.
pub(super) fn stage_project_memory(
    repo: &RepoManifest,
    host: &str,
    host_has_history: bool,
    stage: &Path,
) -> Result<()> {
    let memory = crate::memory::project_memory_file(Path::new(&repo.working_dir))?;
    if let Ok(bytes) = std::fs::read(&memory)
        && !(host_has_history && memory_already_sent(host, &memory, &bytes))
    {
        std::fs::write(stage.join("project_memory.json"), &bytes)?;
    }
    Ok(())
}
