use super::{Agent, Mutex, ServerIdentity, SessionAgents, SwarmMember};

pub(super) fn session_row(
    sessions: &SessionAgents,
    sid: &str,
    agent: &Mutex<Agent>,
    member_info: Option<&SwarmMember>,
    server_identity: &ServerIdentity,
) -> serde_json::Value {
    let is_processing = member_info.is_some_and(|member| member.status == "running");
    let mut last_turn_failure = None;
    let (provider, model, working_dir_str, token_usage) = if let Ok(agent) = agent.try_lock() {
        let usage = agent.last_usage();
        if !is_processing {
            last_turn_failure = sessions.last_turn_failure(sid, &agent);
        }
        (
            Some(agent.provider_name()),
            Some(agent.provider_model()),
            agent.working_dir().map(|p| p.to_string()),
            Some(serde_json::json!({
                "input": usage.input_tokens,
                "output": usage.output_tokens,
                "cache_read": usage.cache_read_input_tokens,
                "cache_write": usage.cache_creation_input_tokens,
            })),
        )
    } else {
        (None, None, None, None)
    };
    let final_working_dir: Option<String> = working_dir_str.or_else(|| {
        member_info.and_then(|m| {
            m.working_dir
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
        })
    });
    let mut row = serde_json::json!({
        "session_id": sid,
        "friendly_name": member_info.and_then(|m| m.friendly_name.clone()),
        "provider": provider,
        "model": model,
        "is_processing": is_processing,
        "working_dir": final_working_dir,
        "swarm_id": member_info.and_then(|m| m.swarm_id.clone()),
        "status": member_info.map(|m| m.status.clone()),
        "detail": member_info.and_then(|m| m.detail.clone()),
        "token_usage": token_usage,
        "server_name": server_identity.name,
        "server_icon": server_identity.icon,
    });
    if let Some(failure) = last_turn_failure {
        row["last_turn_failure"] = failure;
    }
    row
}
