//! A fixed, turn-local speech callback. Unlike workspace tools this follows only
//! the submitting client. No SDK overlay is installed in the hosted namespace.
use super::*;
use crate::protocol::SessionToolDefinition;
use std::time::Duration;

pub(super) const METHOD: &str = "__jarvis_speak";

struct Speech {
    definition: SessionToolDefinition,
    scoped: String,
    session: String,
    origin: String,
}

pub(crate) async fn register_speech(
    registry: &Registry,
    scoped: &str,
    session: &str,
    origin: &str,
) -> Result<()> {
    uuid::Uuid::parse_str(origin).context("Invalid Jarvis submitting client")?;
    let speech = Speech {
        definition: crate::jarvis_voice::speech_tool(),
        scoped: scoped.into(),
        session: session.into(),
        origin: origin.into(),
    };
    registry
        .register(speech.name().into(), Arc::new(speech))
        .await;
    Ok(())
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
        let client = submitting_worker(&self.scoped, &self.origin)?
            .context("Jarvis client is not connected")?;
        let mut request = client.submit(Frame::Call {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name: METHOD.into(),
            bash_terminal_v1: None,
            input,
            session_id: self.session.clone(),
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
