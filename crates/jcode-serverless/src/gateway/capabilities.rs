//! Versioned capabilities advertised in gateway health and worker handshakes.
use std::collections::HashSet;

pub const CAP_TURNS_V1: &str = "turns.v1";
/// Direct Cloud chat, independent of a mobile SSH relay or execution lease.
pub const CAP_MOBILE_CLOUD_V1: &str = "mobile.cloud.v1";
/// Rejoin a running Direct Cloud turn on an enrolled predecessor after a roll.
pub const CAP_MOBILE_OWNER_V1: &str = "mobile.owner.v1";
/// Opt in a single direct, streamed phone turn to the fixed Jarvis speech tool.
pub const CAP_MOBILE_VOICE_V1: &str = "mobile.voice.v1";
/// Observe an original hosted session and continue only its verified revision.
pub const CAP_NATIVE_CONTINUITY_V1: &str = "native.continuity.v1";
/// Preserve exact stopped-attempt admission across rolls. The capability
/// alone never authorizes a send: each chat needs its own after_turn_id.
const CAP_NATIVE_AFTER_TURN_V1: &str = "native.after_turn.v1";
/// Durable, ordered, revision-independent phone input to the original session.
pub const CAP_NATIVE_INBOX_V1: &str = "native.inbox.v1";
/// Explicitly shared, account-verified laptop workers for direct Cloud chats.
pub const CAP_MOBILE_DEVICE_V1: &str = "mobile.device.v1";
/// A separate, locally enrolled computer for account-verified hosted turns.
pub const CAP_OWNER_DEVICE_V1: &str = "env.owner_device.v1";
/// Request-local sandbox access for a native turn with a matching account bearer.
pub const CAP_ENV_SANDBOX_V1: &str = "env.sandbox.v1";
/// Connection-local round trips and read-only worker resource snapshots.
pub const CAP_ENV_STATUS_V1: &str = "env.status.v1";
/// Separate, transient GitHub authorization for phone-submitted sandbox work.
pub const CAP_SANDBOX_GITHUB_V1: &str = "sandbox.github.v1";
/// An exact live computer message can carry Git authority to its sandbox.
pub const CAP_SANDBOX_GITHUB_RELAY_V1: &str = "sandbox.github.relay.v1";
pub const CAP_INFERENCE_JOBS_V1: &str = "inference.jobs.v1";
pub const CAP_WORKER_INFERENCE_V1: &str = "worker_inference.v1";
pub const CAP_WORKER_CALLBACKS_V1: &str = "worker_callbacks.v1";
/// Credential-bearing sign-ins preserve identities backing active native turns.
pub const CAP_LIVE_VAULT_ROUTES_V1: &str = "vault.live_routes.v1";
/// The gateway refuses active OAuth moves that the private proxy cannot preserve.
pub const CAP_LIVE_OAUTH_V1: &str = "vault.live_oauth.v1";
pub const CAP_ACCOUNT_ROUTING_V1: &str = "account_routing.v1";
/// Exact model and saved-account pins are honored rather than silently dropped.
pub const CAP_EXACT_ROUTE_V1: &str = "exact_route.v1";
/// Typed video blocks and submitter-bound media reads.
pub const CAP_VIDEO_INPUT_V1: &str = "video_input.v1";
pub const CAP_JARVIS_V1: &str = "jarvis.v1";
pub const CAP_TURN_CONTEXT_V1: &str = "turn_context.v1";
/// Enforces a per-turn tool ceiling, including nested calls and hosted workers.
pub const CAP_TOOL_SCOPE_V1: &str = "tool_scope.v1";
pub const CAP_TURN_CONTROLS_V1: &str = "turn_controls.v1";
pub const CAP_TURN_CANCEL_V1: &str = "turns.cancel.v1";
/// Move a running top-level Bash receipt, without starting another command.
pub const CAP_TURN_BACKGROUND_V1: &str = "turns.background.v1";
pub const CAP_IDLE_CLOSE_V1: &str = "worker.idle_close.v1";
pub const CAP_EXEC_WORKER_V1: &str = "exec_worker.v1";
pub const CAP_WORKER_WIRE_V1: &str = "wire.worker.v1";
/// A worker can retain one bounded Bash RPC through its terminal receipt.
pub const CAP_BASH_TERMINAL_V1: &str = "bash.terminal.v1";
pub const CAP_OUTPUT_CHUNK_V1: &str = "output_chunk.v1";
pub const CAP_PROBE_ENV_V1: &str = "probe_env.v1";
pub const CAP_RUN_HOOK_V1: &str = "run_hook.v1";
pub const CAP_TURN_PROGRESS_V1: &str = "turns.progress.v1";
pub const CAP_TURN_STREAM_V1: &str = "turns.stream.v1";
pub const CAP_TURN_RECOVERY_V1: &str = "turns.recovery.v1";
pub use jcode_provider_core::recovery::HOSTED_NO_REPLAY;

pub const SERVER_SUPPORTED_CAPABILITIES: &[&str] = &[
    super::upgrade::CAPABILITY,
    super::upgrade::WORKSPACE,
    super::upgrade::MOBILE,
    CAP_TURNS_V1,
    CAP_MOBILE_CLOUD_V1,
    CAP_MOBILE_OWNER_V1,
    CAP_MOBILE_VOICE_V1,
    CAP_NATIVE_CONTINUITY_V1,
    CAP_NATIVE_AFTER_TURN_V1,
    CAP_NATIVE_INBOX_V1,
    CAP_MOBILE_DEVICE_V1,
    CAP_OWNER_DEVICE_V1,
    CAP_ENV_SANDBOX_V1,
    CAP_ENV_STATUS_V1,
    CAP_SANDBOX_GITHUB_V1,
    CAP_SANDBOX_GITHUB_RELAY_V1,
    "client_view.v1",
    "handoff.v1",
    "handoff.guarded.v1",
    "handoff.delivery.v1",
    CAP_TURN_CONTEXT_V1,
    CAP_TOOL_SCOPE_V1,
    CAP_VIDEO_INPUT_V1,
    CAP_JARVIS_V1,
    CAP_TURN_CONTROLS_V1,
    CAP_ACCOUNT_ROUTING_V1,
    // Accepts dated per-turn headroom for a named OpenAI subscription.
    // Not an assertion about the version of the separate vault process.
    "account_quota.v1",
    CAP_LIVE_VAULT_ROUTES_V1,
    CAP_LIVE_OAUTH_V1,
    CAP_WORKER_INFERENCE_V1,
    CAP_INFERENCE_JOBS_V1,
    CAP_WORKER_CALLBACKS_V1,
    CAP_EXACT_ROUTE_V1,
    CAP_TURN_CANCEL_V1,
    CAP_TURN_BACKGROUND_V1,
    CAP_EXEC_WORKER_V1,
    CAP_WORKER_WIRE_V1,
    jcode_form_wire::ATTACH_CAP,
    jcode_form_wire::TURN_CAP,
    CAP_BASH_TERMINAL_V1,
    CAP_OUTPUT_CHUNK_V1,
    CAP_PROBE_ENV_V1,
    CAP_RUN_HOOK_V1,
    CAP_TURN_PROGRESS_V1,
    CAP_TURN_STREAM_V1,
    CAP_TURN_RECOVERY_V1,
];

/// Health is a promise about the installed handlers, not just the build.
pub(super) fn advertised(handlers: &super::GatewayHandlers) -> Vec<&'static str> {
    let sandbox = handlers.turn_executor.is_some() && handlers.account_verifier.is_some();
    let mobile = sandbox && handlers.mobile_models.is_some();
    SERVER_SUPPORTED_CAPABILITIES
        .iter()
        .filter(|&&cap| match cap {
            CAP_ENV_SANDBOX_V1 | super::upgrade::WORKSPACE => sandbox,
            CAP_MOBILE_OWNER_V1 => cfg!(target_os = "linux") && mobile,
            CAP_SANDBOX_GITHUB_RELAY_V1 => mobile,
            CAP_TURN_BACKGROUND_V1 | CAP_ENV_STATUS_V1 => handlers.turn_executor.is_some(),
            CAP_MOBILE_DEVICE_V1 | CAP_OWNER_DEVICE_V1 => {
                mobile && handlers.mobile_device.is_some()
            }
            CAP_MOBILE_CLOUD_V1
            | super::upgrade::MOBILE
            | CAP_MOBILE_VOICE_V1
            | CAP_NATIVE_INBOX_V1
            | CAP_NATIVE_CONTINUITY_V1
            | CAP_NATIVE_AFTER_TURN_V1
            | CAP_SANDBOX_GITHUB_V1
            | jcode_form_wire::ATTACH_CAP => mobile,
            _ => true,
        })
        .copied()
        .collect()
}

/// Verify that a client advertising `X-Jcode-Capabilities` supports all
/// `required` capabilities. Clients that do not send the header are treated as
/// unspecified (legacy/curl) so basic tooling keeps working.
pub fn check_capabilities(
    header: Option<&str>,
    required: &[&str],
) -> std::result::Result<(), Vec<String>> {
    let Some(raw) = header else {
        return Ok(());
    };
    let offered: HashSet<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let missing: Vec<String> = required
        .iter()
        .filter(|req| !offered.contains(**req))
        .map(|s| (*s).to_string())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing)
    }
}
