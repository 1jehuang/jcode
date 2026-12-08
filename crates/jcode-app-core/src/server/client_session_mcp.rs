//! Register Subscribe's authoritative MCP snapshot on the bound live agent.
use super::*;

pub(super) async fn register(
    agent: &Arc<Mutex<Agent>>,
    event_tx: &mpsc::UnboundedSender<ServerEvent>,
    pool: &Arc<crate::mcp::SharedMcpPool>,
    session_id: &str,
    working_dir: Option<PathBuf>,
) {
    let agent = Arc::clone(agent);
    let guard = Arc::clone(&agent).try_lock_owned();
    let busy = guard.is_err();
    let event_tx = event_tx.clone();
    let pool = Arc::clone(pool);
    let session_id = session_id.to_string();
    let update = async move {
        let guard = match guard {
            Ok(guard) => guard,
            Err(_) => agent.lock_owned().await,
        };
        let working_dir = working_dir.or_else(|| guard.working_dir().map(PathBuf::from));
        // Keep updates serialized on this agent; registration starts network
        // connections in the background and never waits for a handshake.
        guard
            .registry()
            .register_mcp_tools_for_dir(Some(event_tx), Some(pool), Some(session_id), working_dir)
            .await;
    };
    if busy {
        crate::runtime_activity::spawn(update);
    } else {
        update.await;
    }
}
