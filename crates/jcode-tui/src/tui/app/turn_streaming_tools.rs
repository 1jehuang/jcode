// Purpose: Track raw JSON for each in-flight streaming tool call.
use super::*;

/// Keep raw JSON separate for every in-flight call. Unkeyed providers address
/// the most recently started call, preserving the legacy sequential behavior.
#[derive(Default)]
pub(super) struct PendingStreamingTools {
    pub(super) calls: Vec<(ToolCall, String)>,
}

impl PendingStreamingTools {
    pub(super) fn start(&mut self, tool: ToolCall) {
        self.calls.push((tool, String::new()));
    }

    pub(super) fn signature(&mut self, id: &str, signature: &str) {
        if let Some((tool, _)) = self.calls.iter_mut().find(|(tool, _)| tool.id == id) {
            tool.thought_signature = Some(signature.to_owned());
        }
    }

    pub(super) fn drain(&mut self) -> impl Iterator<Item = ToolCall> + '_ {
        self.calls.drain(..).map(|(mut tool, input)| {
            tool.input = ToolCall::parse_streamed_input_to_object(&input);
            tool.refresh_intent_from_input();
            tool
        })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.calls.clear();
    }
}
