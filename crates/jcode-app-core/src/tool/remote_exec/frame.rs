//! Worker messages shared by the JSON and Form codecs.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Frame {
    Call {
        id: u64,
        name: String,
        input: Value,
        session_id: String,
        message_id: String,
        tool_call_id: String,
        working_dir: Option<PathBuf>,
        #[serde(default)]
        outer_handoff: bool,
        /// Total execution limit in ms. Only the gateway may request this
        /// on a stream offering `bash.terminal.v1`, never the tool input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bash_terminal_v1: Option<u64>,
    },
    Infer {
        id: u64,
        binding: String,
        messages: Vec<crate::message::Message>,
        tools: Vec<crate::message::ToolDefinition>,
        system: String,
        /// The worker acknowledges support by using InferCallback, never a
        /// generic event that a legacy runtime might execute without a reply.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        callback_v1: Option<inference::Mode>,
    },
    // A resume has no model input. An answer is only a previously observed
    // callback result, never an instruction to start work.
    InferResume {
        id: u64,
        through: u64,
        answer: Option<inference_jobs::Answer>,
    },
    InferAck {
        id: u64,
        through: u64,
        answer: Option<inference_jobs::Answer>,
    },
    InferPart {
        id: u64,
        seq: u64,
        part: inference_jobs::Part,
    },
    InferGone {
        id: u64,
    },
    InferCallback {
        id: u64,
        request_id: String,
        tool_name: String,
        input: Value,
    },
    InferReceipt {
        id: u64,
        request_id: String,
        content: String,
        is_error: bool,
    },
    InferEvent {
        id: u64,
        event: Box<crate::message::StreamEvent>,
        /// Token counter layout only, never an account, provider or price.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_includes_cache: Option<bool>,
    },
    InferEnd {
        id: u64,
        error: Option<String>,
    },
    Cancel {
        id: u64,
    },
    HandoffRequest {
        id: u64,
    },
    // Negotiated owner control, not a tool. Never treat an intentional
    // gateway shutdown of the registration as a recoverable I/O gap.
    DeviceRevoke,
    // Negotiated lifecycle hint only. No address, grant or operation can cross it.
    DeviceDrain {
        draining: bool,
    },
    // Stop during a transport gap addresses only the predecessor's job.
    ReceiptCancel {
        id: u64,
        session_id: String,
    },
    ProbeEnv {
        id: u64,
        working_dir: Option<PathBuf>,
        // Older probe-capable peers ignore this field and send normal EnvInfo.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        health_only: bool,
        // Only a managed sandbox's first stdio probe makes this offer.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wire_form_v1: bool,
    },
    EnvInfo {
        id: u64,
        info: WorkerEnvInfo,
        // Managed stdio workers have no HTTP handshake. Only their private
        // startup probe may enable this extension on the gateway.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        status_v1: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wire_form_v1_ack: bool,
    },
    // Echoes contain no workspace data. Never time a filesystem operation
    // or a tool call as a network round trip.
    EnvPing {
        id: u64,
    },
    EnvPong {
        id: u64,
    },
    // Return the original owner Bash result. Neither frame can
    // describe or start a tool. The id is the original gateway RPC id.
    ReceiptLookup {
        id: u64,
        session_id: String,
    },
    ReceiptMiss {
        id: u64,
    },
    EnvResources {
        id: u64,
        session_id: String,
    },
    EnvResourcesInfo {
        id: u64,
        resources: resources::Resources,
    },
    RunHook {
        id: u64,
        command: String,
        stdin_json: String,
        working_dir: Option<PathBuf>,
        timeout_ms: u64,
    },
    HookResult {
        id: u64,
        outcome: RemoteHookOutcome,
    },
    OutputChunk {
        id: u64,
        stream: String,
        data: String,
    },
    Result {
        id: u64,
        output: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        metadata: Option<Value>,
        #[serde(default)]
        images: Vec<WireImage>,
        #[serde(default)]
        error: Option<String>,
    },
}
