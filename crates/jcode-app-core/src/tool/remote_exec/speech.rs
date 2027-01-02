//! A fixed, turn-local speech callback. Unlike workspace tools this follows only
//! the submitting client. No SDK overlay is installed in the hosted namespace.
use super::*;
use crate::protocol::SessionToolDefinition;
use std::time::Duration;

pub(super) const METHOD: &str = "__jarvis_speak";

struct Speech {
    definition: SessionToolDefinition,
    scoped: String,
    target: Target,
}

enum Target {
    Worker { session: String, origin: String },
    Phone(Box<dyn Fn(&str) -> bool + Send + Sync>),
}

pub(crate) async fn register_speech(
    registry: &Registry,
    scoped: &str,
    session: &str,
    origin: &str,
) -> Result<()> {
    uuid::Uuid::parse_str(origin).context("Invalid Jarvis submitting client")?;
    register(
        registry,
        scoped,
        Target::Worker {
            session: session.into(),
            origin: origin.into(),
        },
    )
    .await;
    Ok(())
}

pub(crate) async fn register_mobile_speech(
    registry: &Registry,
    scoped: &str,
    sink: impl Fn(&str) -> bool + Send + Sync + 'static,
) {
    register(registry, scoped, Target::Phone(Box::new(sink))).await;
}

async fn register(registry: &Registry, scoped: &str, target: Target) {
    let speech = Speech {
        definition: crate::jarvis_voice::speech_tool(),
        scoped: scoped.into(),
        target,
    };
    registry
        .register(speech.name().into(), Arc::new(speech))
        .await;
}

#[async_trait::async_trait]
impl Tool for Speech {
    fn name(&self) -> &str {
        &self.definition.name
    }

    fn description(&self) -> &str {
        &self.definition.description
    }

    fn parameters_schema(&self) -> Value {
        self.definition.parameters.clone()
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        anyhow::ensure!(ctx.session_id == self.scoped, "Jarvis session changed");
        let (session, origin) = match &self.target {
            Target::Worker { session, origin } => (session, origin),
            Target::Phone(enqueue) => {
                let text = crate::jarvis_voice::speech_text(input)?;
                anyhow::ensure!(
                    enqueue(&text),
                    "Mobile speech unavailable. Respond on screen instead."
                );
                return Ok(ToolOutput::new(crate::jarvis_voice::speech_receipt(&text)));
            }
        };
        let client =
            submitting_worker(&self.scoped, origin)?.context("Jarvis client is not connected")?;
        let mut request = client.submit(Frame::Call {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name: METHOD.into(),
            bash_terminal_v1: None,
            outer_handoff: false,
            input,
            session_id: session.clone(),
            message_id: ctx.message_id,
            tool_call_id: ctx.tool_call_id,
            working_dir: None,
        })?;
        // This is a queue receipt, not a wait for audio playback. Do not
        // replay speech or return arbitrary attachments after a lost reply.
        match request.recv(Duration::from_secs(15)).await {
            Ok(Frame::Result {
                error: None,
                output,
                ..
            }) if output.len() <= 8192 => Ok(ToolOutput::new(output)),
            Ok(Frame::Result { error: Some(_), .. }) => {
                anyhow::bail!("Jarvis client declined speech. Respond on screen instead.")
            }
            _ => Err(
                UnknownToolOutcome::new("No Jarvis queue receipt. Do not repeat speech.").into(),
            ),
        }
    }
}
