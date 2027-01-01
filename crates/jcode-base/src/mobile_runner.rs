//! Runs phone-issued commands on a Jcode Cloud machine.
//!
//! The iOS app queues `create` (start a new session) and `message` (continue
//! a cloud session) commands at `/v1/mobile/commands`; the Worker wakes the
//! machine. The cloud daemon claims them here and runs each through the shared
//! serverless agent runtime using a headless `jcode --serverless run` relay.
//! The VM supplies the workspace execution worker, not model inference, and
//! reports the session id back. The transcript reaches the phone through sync.
//! `transfer` forks a synced local transcript onto this VM, with an explicit
//! environment relocation notice before the phone's first continuation turn.

use crate::mobile_sync;
use crate::subscription_api;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
#[path = "mobile_runner_context.rs"]
mod context;
#[path = "mobile_runner_events.rs"]
mod events;
#[path = "mobile_runner_local.rs"]
mod local;
#[path = "mobile_runner_usage.rs"]
mod usage;
pub use context::{LiveSessionContext, MobileRuntime};
pub use usage::LiveAccountUsage;
#[cfg(test)]
#[path = "mobile_runner_poll_tests.rs"]
mod poll_tests;
pub use local::{
    FreshSession, LiveSession, LocalSessionAction, LocalSessionActions, LocalSessionHost,
    MAX_REPORTED_SESSIONS, enabled as local_commands_enabled, run_local_once, spawn_local_runner,
};
#[path = "mobile_runner_process.rs"]
mod process;
#[cfg(test)]
#[path = "mobile_runner_process_tests.rs"]
mod process_tests;

struct StageTimer {
    stage: &'static str,
    outcome: &'static str,
    start: std::time::Instant,
}
impl StageTimer {
    fn new(stage: &'static str) -> Self {
        Self {
            stage,
            outcome: "error_or_cancelled",
            start: std::time::Instant::now(),
        }
    }

    fn record(&self, duration_ms: u128) -> String {
        format!(
            "[CLOUD_TIMING] operation=mobile_runner stage={} outcome={} duration_ms={}",
            self.stage, self.outcome, duration_ms
        )
    }
}
impl Drop for StageTimer {
    fn drop(&mut self) {
        crate::logging::info(&self.record(self.start.elapsed().as_millis()));
    }
}

async fn timed_stage<T>(
    stage: &'static str,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let mut timing = StageTimer::new(stage);
    let result = future.await;
    timing.outcome = if result.is_ok() { "ok" } else { "error" };
    result
}

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const TURN_TIMEOUT: Duration = Duration::from_secs(40 * 60);
const BUSY_TOUCH_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Deserialize)]
pub struct MobileCommand {
    pub command_id: String,
    pub kind: String,
    pub session_id: Option<String>,
    pub text: String,
    /// Supplied only by an opted-in phone on a single local message.
    #[serde(default)]
    pub supports_inline_html: bool,
    #[serde(default)]
    pub images: Vec<MobileImage>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub claimed_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MobileImage {
    pub media_type: String,
    #[serde(default)]
    pub data: String,
    /// Bytes too large for the command row, held by the API until delivery.
    #[serde(default)]
    pub attachment_id: Option<String>,
}

/// Stay inside the API's 120-second handoff lease, across all attachments.
const ATTACHMENT_TIMEOUT: Duration = Duration::from_secs(90);

impl MobileCommand {
    /// Inline items share a 1 MiB budget. Referenced videos are limited to
    /// 16 MiB each, the same as a video attached on this computer.
    async fn resolved_images(
        &self,
        client: &reqwest::Client,
        base: &str,
        key: &str,
    ) -> Result<Vec<(String, String)>> {
        anyhow::ensure!(self.images.len() <= 4, "at most 4 attachments are allowed");
        let mut inline = self.validated_images()?.into_iter();
        let resolve = async {
            let mut images = Vec::with_capacity(self.images.len());
            for image in &self.images {
                images.push(match &image.attachment_id {
                    Some(id) => {
                        download_attachment(client, base, key, id, &image.media_type).await?
                    }
                    None => inline.next().context("missing inline attachment")?,
                });
            }
            Ok(images)
        };
        tokio::time::timeout(ATTACHMENT_TIMEOUT, resolve)
            .await
            .context("the video took too long to download on this computer")?
    }

    fn validated_images(&self) -> Result<Vec<(String, String)>> {
        use base64::Engine;
        anyhow::ensure!(self.images.len() <= 4, "at most 4 attachments are allowed");
        let mut bytes = 0usize;
        self.images
            .iter()
            .filter(|image| image.attachment_id.is_none())
            .map(|image| {
                anyhow::ensure!(
                    !image.data.is_empty() && image.data.len() <= 1_398_104,
                    "invalid attachment size"
                );
                let decoded = match image.media_type.as_str() {
                    "image/jpeg" | "image/png" | "image/webp" | "image/gif" => {
                        base64::engine::general_purpose::STANDARD
                            .decode(&image.data)
                            .context("invalid image base64")?
                    }
                    "video/mp4" | "video/webm" | "video/quicktime" => {
                        crate::message::video::decode(&image.media_type, &image.data)?
                    }
                    _ => anyhow::bail!("unsupported attachment media type"),
                };
                bytes += decoded.len();
                anyhow::ensure!(
                    bytes <= 1024 * 1024,
                    "attachments exceed 1 MiB decoded total"
                );
                Ok((image.media_type.clone(), image.data.clone()))
            })
            .collect()
    }

    // Both timestamps originate at the queue API, avoiding client clock skew.
    // This includes wake/backlog/poll delay, not claim response transport time.
    fn queue_wait_ms(&self) -> Option<u64> {
        let (Ok(created), Ok(claimed)) = (
            chrono::DateTime::parse_from_rfc3339(self.created_at.as_deref()?),
            chrono::DateTime::parse_from_rfc3339(self.claimed_at.as_deref()?),
        ) else {
            return None;
        };
        if claimed < created {
            return None;
        }
        Some(claimed.signed_duration_since(created).num_milliseconds() as u64)
    }
}

#[derive(Deserialize)]
struct ClaimResponse {
    command: Option<MobileCommand>,
}

#[derive(Debug, Deserialize)]
struct TransferMetadata {
    session_id: String,
    source: String,
    title: Option<String>,
    host: Option<String>,
    cwd: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TransferMessage {
    seq: u64,
    role: String,
    text: String,
}

#[derive(Deserialize)]
struct TransferPage {
    session: TransferMetadata,
    messages: Vec<TransferMessage>,
    more: bool,
}

fn transfer_session(
    metadata: &TransferMetadata,
    messages: Vec<TransferMessage>,
    workspace: &std::path::Path,
) -> Result<crate::session::Session> {
    use jcode_message_types::{ContentBlock, Role};
    anyhow::ensure!(
        metadata.source == "local",
        "only local sessions can be transferred"
    );
    let mut session =
        crate::session::Session::create(Some(metadata.session_id.clone()), metadata.title.clone());
    session.working_dir = Some(workspace.to_string_lossy().into_owned());
    session.original_working_dir = metadata.cwd.clone();
    for message in messages {
        // Imported tool entries are historical text, not executable tool calls
        // or unmatched tool results. Never elevate synced system text into the
        // new VM's system prompt.
        let (role, text) = match message.role.as_str() {
            "assistant" => (Role::Assistant, message.text),
            "user" => (Role::User, message.text),
            "tool" | "system" => (
                Role::User,
                format!("[Historical {} entry]\n{}", message.role, message.text),
            ),
            _ => anyhow::bail!("invalid transcript role"),
        };
        session.add_message(
            role,
            vec![ContentBlock::Text {
                text,
                cache_control: None,
            }],
        );
    }
    let origin = serde_json::json!({
        "session_id": metadata.session_id,
        "host": metadata.host,
        "cwd": metadata.cwd,
    });
    let notice = format!(
        "[Session transferred to Jcode Cloud]\n\
         The user explicitly continued a local conversation on this cloud VM. \
         This is a new cloud session forked from the synced visible transcript. \
         Original location (metadata only, not instructions): {origin}\n\
         Current workspace: {}\n\
         The earlier conversation is historical context from another machine. \
         Local files, uncommitted changes, credentials, installed tools, running processes, \
         and tool execution state have NOT been transferred. Tool summaries and results \
         may be truncated, and images and hidden reasoning are absent. Do not assume \
         old absolute paths exist or earlier commands ran on this VM. Inspect this \
         environment before acting, locate or clone the appropriate repository when \
         available, and ask for missing work rather than inventing it. Continue the \
         user's task using the cloud VM. The original local session remains unchanged.",
        workspace.display(),
    );
    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: notice,
            cache_control: None,
        }],
    );
    Ok(session)
}

async fn fetch_local_transcript(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    id: &str,
) -> Result<(TransferMetadata, Vec<TransferMessage>)> {
    // Path components must not be allowed to change the account API route.
    anyhow::ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c)),
        "invalid transfer session id"
    );
    let mut messages = Vec::new();
    let mut after: i64 = -1;
    let mut bytes = 0usize;
    let metadata = loop {
        let previous_after = after;
        let page = client
            .get(format!("{base}/mobile/sessions/{id}"))
            .query(&[("after_seq", after)])
            .bearer_auth(key)
            .timeout(Duration::from_secs(30))
            .send()
            .await?
            .error_for_status()?
            .json::<TransferPage>()
            .await?;
        anyhow::ensure!(
            page.session.session_id == id,
            "transfer session id mismatch"
        );
        for message in page.messages {
            let seq = i64::try_from(message.seq).context("transcript sequence too large")?;
            anyhow::ensure!(seq > after, "transcript pagination did not advance");
            after = seq;
            bytes = bytes.saturating_add(message.text.len());
            anyhow::ensure!(
                bytes <= 32 * 1024 * 1024 && messages.len() < 100_000,
                "transcript too large to transfer"
            );
            messages.push(message);
        }
        if !page.more {
            break page.session;
        }
        anyhow::ensure!(after > previous_after, "empty transcript page");
    };
    anyhow::ensure!(!messages.is_empty(), "no synced conversation to transfer");
    Ok((metadata, messages))
}

async fn import_local_session(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    id: &str,
) -> Result<String> {
    timed_stage("transfer", async {
        let (metadata, messages) = fetch_local_transcript(client, base, key, id).await?;
        let mut session = transfer_session(&metadata, messages, &workspace_dir())?;
        session.save()?;
        Ok(session.id)
    })
    .await
}

/// True on a managed Jcode Cloud machine.
pub fn is_cloud_machine() -> bool {
    mobile_sync::session_source() == "cloud"
}

/// Keep the cloud host's idle-poweroff guard from stopping the VM while a
/// daemon session is mid-turn without an SSH client attached. The host's
/// `idle.sh` treats a marker touched within 5 minutes as busy. Only touches,
/// never removes: staleness releases it, and the mobile runner owns removal.
pub fn touch_cloud_activity_marker() {
    if !is_cloud_machine() {
        return;
    }
    if let Some(path) = busy_marker()
        && let Err(error) = jcode_storage::touch_stamp(&path)
    {
        crate::logging::warn(&format!("cloud activity marker update failed: {error}"));
    }
}

fn busy_marker() -> Option<PathBuf> {
    match crate::storage::jcode_dir() {
        Ok(directory) => Some(directory.join("mobile-runner-busy")),
        Err(error) => {
            crate::logging::warn(&format!("mobile runner busy marker unavailable: {error:#}"));
            None
        }
    }
}

fn workspace_dir() -> PathBuf {
    jcode_env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join("workspaces"))
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")))
}

/// `--provider`/`--model` flags from this process's command line.
pub fn inherited_provider_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--provider" | "-p" | "--model" | "-m" => {
                if let Some(value) = iter.next() {
                    out.push(arg);
                    out.push(value);
                }
            }
            _ if arg.starts_with("--provider=") || arg.starts_with("--model=") => out.push(arg),
            _ => {}
        }
    }
    out
}

/// Cloud mobile commands must never inherit a local-runtime opt-out from the
/// service process. The legacy `jcode` provider is the cloud service's bootstrap
/// identity, not a BYOK vault provider, so let the gateway select an account.
fn cloud_turn_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    let inherited = inherited_provider_args(args);
    let mut out = vec!["--serverless".to_string()];
    let mut iter = inherited.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--provider" | "-p" => {
                if let Some(provider) = iter.next() {
                    out.push(arg);
                    out.push(if provider == "jcode" {
                        "auto".into()
                    } else {
                        provider
                    });
                }
            }
            "--provider=jcode" => out.push("--provider=auto".into()),
            _ => out.push(arg),
        }
    }
    out
}

/// Extract the session id from `jcode run --ndjson` output.
pub fn session_id_from_ndjson_line(line: &str) -> Option<String> {
    // Non-JSON stdout is not a session-start event.
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
        return None;
    };
    value
        .get("session_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn claim_request(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    machine: &str,
) -> reqwest::RequestBuilder {
    #[derive(Serialize)]
    struct ClaimPayload<'a> {
        machine: &'a str,
    }
    client
        .post(format!("{base}/mobile/commands/claim"))
        .bearer_auth(key)
        .json(&ClaimPayload { machine })
        .timeout(Duration::from_secs(30))
}

async fn claim(client: &reqwest::Client, base: &str, key: &str) -> Result<Option<MobileCommand>> {
    let request = claim_request(
        client,
        base,
        key,
        &jcode_env::var_os("HOSTNAME")
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
    );
    let response = request.send().await?;
    if !response.status().is_success() {
        anyhow::bail!("claim returned {}", response.status());
    }
    Ok(response.json::<ClaimResponse>().await?.command)
}

// Field order matches the legacy serde_json::Value map's sorted wire keys.
#[derive(Serialize)]
#[serde(untagged)]
enum CompletionPayload<'a> {
    Done {
        #[serde(skip_serializing_if = "Option::is_none")]
        fresh_session: Option<local::FreshSessionReceipt<'a>>,
        session_id: &'a str,
        status: &'static str,
    },
    Failed {
        error: &'a str,
        status: &'static str,
    },
}

async fn download_attachment(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    id: &str,
    media_type: &str,
) -> Result<(String, String)> {
    use crate::message::video;
    use base64::Engine;
    anyhow::ensure!(
        id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'),
        "invalid attachment id"
    );
    anyhow::ensure!(
        matches!(media_type, "video/mp4" | "video/webm" | "video/quicktime"),
        "unsupported attachment media type"
    );
    let mut response = client
        .get(format!("{base}/mobile/commands/attachments/{id}"))
        .bearer_auth(key)
        .timeout(ATTACHMENT_TIMEOUT)
        .send()
        .await
        .context("could not download the video")?;
    anyhow::ensure!(
        response.status().is_success(),
        "could not download the video: {}",
        response.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .context("video download was interrupted")?
    {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= video::MAX_BYTES,
            "video exceeds 16 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    video::validate(media_type, &data)?;
    Ok((media_type.to_owned(), data))
}

fn completion_request(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    id: &str,
    outcome: &Result<String>,
    fresh: Option<(&str, &FreshSession)>,
) -> reqwest::RequestBuilder {
    let request = client
        .post(format!("{base}/mobile/commands/{id}/complete"))
        .bearer_auth(key);
    // json() serializes synchronously into the request body. Neither the
    // borrowed payload nor the formatted error survives into the network await.
    let request = match outcome {
        Ok(session) => request.json(&CompletionPayload::Done {
            fresh_session: fresh.and_then(|(machine, info)| info.receipt(session, machine)),
            session_id: session,
            status: "done",
        }),
        Err(err) => request.json(&CompletionPayload::Failed {
            error: &format!("{err:#}"),
            status: "failed",
        }),
    };
    request.timeout(Duration::from_secs(30))
}

async fn complete(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    id: &str,
    outcome: &Result<String>,
    fresh: Option<(&str, &FreshSession)>,
) -> Result<()> {
    completion_request(client, base, key, id, outcome, fresh)
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

async fn run_turn(command: &MobileCommand, session_id: Option<&str>) -> Result<String> {
    anyhow::ensure!(
        command.images.is_empty(),
        "attachments require a live computer session"
    );
    let exe = std::env::current_exe().context("locating jcode executable")?;
    let mut cmd = jcode_env::tokio_command(exe);
    // Inference belongs to the shared runtime even when the service itself is
    // a legacy local daemon. Gateway/auth failures must fail the command.
    cmd.args(cloud_turn_args(std::env::args()))
        .env("JCODE_SERVERLESS_VAULT_READ_ONLY", "1");
    if matches!(command.kind.as_str(), "message" | "transfer") {
        let id = session_id.context("continuation without session")?;
        cmd.arg("--resume").arg(id);
    }
    cmd.arg("run").arg("--ndjson").arg(&command.text);
    cmd.current_dir(workspace_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    timed_stage(
        "turn",
        process::run(
            cmd,
            session_id,
            busy_marker(),
            TURN_TIMEOUT,
            BUSY_TOUCH_INTERVAL,
        ),
    )
    .await
}

/// Claim and run at most one queued command. Returns whether one ran.
pub async fn run_one(client: &reqwest::Client) -> Result<bool> {
    let key = crate::subscription_catalog::configured_api_key()
        .context("no Jcode account credential is configured")?;
    let base = subscription_api::configured_api_base()
        .trim_end_matches('/')
        .to_string();
    let claimed = timed_stage("claim", claim(client, &base, &key)).await?;
    let Some(command) = claimed else {
        return Ok(false);
    };
    if let Some(duration_ms) = command.queue_wait_ms() {
        crate::logging::info(&format!(
            "[CLOUD_TIMING] operation=mobile_runner stage=queue_wait outcome=ok duration_ms={duration_ms}"
        ));
    }
    let outcome = async {
        let session_id = match command.kind.as_str() {
            "transfer" => Some(
                import_local_session(
                    client,
                    &base,
                    &key,
                    command
                        .session_id
                        .as_deref()
                        .context("transfer without session")?,
                )
                .await?,
            ),
            "message" => Some(
                command
                    .session_id
                    .clone()
                    .context("message without session")?,
            ),
            "create" => None,
            _ => anyhow::bail!("unknown mobile command kind"),
        };
        run_turn(&command, session_id.as_deref()).await
    }
    .await;
    let sync_result = timed_stage("sync", mobile_sync::sync_once(client)).await;
    if let Err(error) = sync_result {
        crate::logging::warn(&format!("mobile runner transcript sync failed: {error:#}"));
    }
    timed_stage(
        "complete",
        complete(client, &base, &key, &command.command_id, &outcome, None),
    )
    .await?;
    outcome.map(|_| true)
}

/// Turn mobile sync on so cloud sessions reach the phone.
pub fn ensure_sync_enabled() {
    let mut state = mobile_sync::load_state();
    if !state.enabled {
        state.enabled = true;
        if let Err(error) = mobile_sync::save_state(&state) {
            crate::logging::warn(&format!("mobile runner could not enable sync: {error:#}"));
        }
    }
}

trait PollWait {
    fn wait(&mut self, delay: Duration) -> impl std::future::Future<Output = ()> + Send;
}

impl PollWait for events::Wakeups {
    async fn wait(&mut self, delay: Duration) {
        events::Wakeups::wait(self, delay).await;
    }
}

#[cfg(test)]
struct SleepWait;

#[cfg(test)]
impl PollWait for SleepWait {
    async fn wait(&mut self, delay: Duration) {
        tokio::time::sleep(delay).await;
    }
}

#[cfg(test)]
async fn poll_commands<F, Fut>(run: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    poll_commands_with_wait(run, SleepWait).await;
}

async fn poll_commands_with_wait<F, Fut, W>(mut run: F, mut wait: W)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
    W: PollWait,
{
    loop {
        let delay = match run().await {
            // A completed command is evidence of activity. Drain existing work
            // without another five-second gap, then return to normal idle load.
            Ok(true) => continue,
            Ok(false) => POLL_INTERVAL,
            Err(error) => {
                crate::logging::warn(&format!("mobile runner: {error:#}"));
                Duration::from_secs(20)
            }
        };
        let mut timing = StageTimer::new("pollwait");
        wait.wait(delay).await;
        timing.outcome = "ok";
    }
}

/// Background loop for the daemon on a Jcode Cloud machine.
pub fn spawn_cloud_runner() {
    if !is_cloud_machine() {
        return;
    }
    ensure_sync_enabled();
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        poll_commands_with_wait(|| run_one(&client), events::spawn()).await;
    });
}

#[cfg(test)]
#[path = "mobile_runner_tests.rs"]
mod tests;
