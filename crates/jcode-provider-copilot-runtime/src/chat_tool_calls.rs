use jcode_message_types::StreamEvent;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};

#[derive(Default)]
pub(super) struct IndexedToolCalls(BTreeMap<u64, ToolCall>);

#[derive(Default)]
struct ToolCall {
    id: String,
    name: String,
    arguments: String,
    thought_signature: Option<String>,
    emitted_id: Option<String>,
}

impl IndexedToolCalls {
    pub(super) fn apply(
        &mut self,
        delta: &Value,
        pending: &mut VecDeque<StreamEvent>,
    ) -> anyhow::Result<()> {
        let index = delta["index"].as_u64().unwrap_or(0);
        let call = self.0.entry(index).or_default();
        if let Some(id) = delta["id"].as_str().map(str::trim)
            && !id.is_empty()
            && call.id != id
        {
            anyhow::ensure!(
                call.id.is_empty(),
                "Copilot: conflicting tool IDs at index {index}"
            );
            call.id.push_str(id);
        }
        let function = &delta["function"];
        if call.emitted_id.is_none()
            && let Some(name) = function["name"].as_str().map(str::trim)
        {
            let fragment = name.strip_prefix(&call.name).unwrap_or(name);
            call.name.push_str(fragment);
        }
        match &function["arguments"] {
            Value::Null => {}
            Value::String(fragment) => call.arguments.push_str(fragment),
            args => call.arguments.push_str(&args.to_string()),
        }
        if let Some(signature) = delta["extra_content"]["google"]["thought_signature"]
            .as_str()
            .filter(|value| !value.is_empty())
        {
            call.thought_signature = Some(signature.to_string());
        }
        // A start event fixes the name. Wait for arguments or the end of a zero-argument call.
        if !call.arguments.is_empty() {
            call.progress(index, pending);
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, pending: &mut VecDeque<StreamEvent>) {
        for (index, call) in std::mem::take(&mut self.0) {
            call.finish(index, pending);
        }
    }
}

impl ToolCall {
    fn progress(&mut self, index: u64, pending: &mut VecDeque<StreamEvent>) {
        if self.id.is_empty() || self.name.is_empty() {
            return;
        }

        let emitted_id = self.emitted_id.get_or_insert_with(|| {
            let id = if self.id == format!("{}:{index}", self.name) {
                jcode_base::id::new_id("toolu")
            } else {
                self.id.clone()
            };
            pending.push_back(StreamEvent::ToolUseStart {
                id: id.clone(),
                name: self.name.clone(),
            });
            id
        });
        if !self.arguments.is_empty() {
            pending.push_back(StreamEvent::ToolInputDeltaFor {
                id: emitted_id.clone(),
                delta: std::mem::take(&mut self.arguments),
            });
        }
    }

    fn finish(mut self, index: u64, pending: &mut VecDeque<StreamEvent>) {
        self.progress(index, pending);
        let Some(id) = self.emitted_id else {
            jcode_base::logging::warn(&format!(
                "Chat Completions dropped incomplete tool call (id={} name={} args_len={})",
                self.id,
                self.name,
                self.arguments.len()
            ));
            return;
        };
        pending.push_back(StreamEvent::ToolUseEndFor { id: id.clone() });
        if let Some(signature) = self.thought_signature {
            pending.push_back(StreamEvent::ToolUseSignatureFor { id, signature });
        }
    }
}
