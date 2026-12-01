//! Ask the user a multiple-choice question answered in the client's picker.
//!
//! The question rides the existing stdin request channel to the attached
//! client, which shows the options in its inline arrow-key picker and replies
//! with an encoded [`UserQuestionAnswer`].
use super::{StdinInputRequest, Tool, ToolContext, ToolOutput};
use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use jcode_message_types::user_question::{UserQuestionAnswer, UserQuestionOption};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) const ASK_USER_NAME: &str = "ask_user";
const MAX_OPTIONS: usize = 9;
const MAX_LABEL_CHARS: usize = 120;
const MAX_DESCRIPTION_CHARS: usize = 240;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub(super) struct AskUserTool {
    timeout: Duration,
}

impl AskUserTool {
    pub(super) fn new() -> Self {
        Self {
            timeout: ANSWER_TIMEOUT,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OptionInput {
    Label(String),
    Full {
        label: String,
        #[serde(default)]
        description: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    question: String,
    options: Vec<OptionInput>,
    #[serde(default = "default_allow_custom")]
    allow_custom: bool,
    #[serde(rename = "intent")]
    _intent: Option<String>,
}

fn default_allow_custom() -> bool {
    true
}

fn normalize_options(options: Vec<OptionInput>) -> Result<Vec<UserQuestionOption>> {
    if options.is_empty() {
        bail!("options must contain at least one answer");
    }
    if options.len() > MAX_OPTIONS {
        bail!("options may contain at most {MAX_OPTIONS} answers");
    }
    let mut normalized: Vec<UserQuestionOption> = Vec::with_capacity(options.len());
    for option in options {
        let (label, description) = match option {
            OptionInput::Label(label) => (label, None),
            OptionInput::Full { label, description } => (label, description),
        };
        let label = single_line(&label, MAX_LABEL_CHARS);
        if label.is_empty() {
            bail!("option labels must not be empty");
        }
        if normalized.iter().any(|existing| existing.label == label) {
            bail!("option labels must be unique: {label:?}");
        }
        normalized.push(UserQuestionOption {
            label,
            description: description
                .map(|text| single_line(&text, MAX_DESCRIPTION_CHARS))
                .unwrap_or_default(),
        });
    }
    Ok(normalized)
}

/// Picker rows hold one logical line, so collapse whitespace and cap length.
fn single_line(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut truncated: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    truncated.push('…');
    truncated
}

fn describe_answer(answer: &UserQuestionAnswer, options: &[UserQuestionOption]) -> String {
    match answer {
        UserQuestionAnswer::Choice { index, label } => {
            let label = options
                .get(*index)
                .map(|option| option.label.as_str())
                .unwrap_or(label);
            format!("The user selected option {}: {label}", index + 1)
        }
        UserQuestionAnswer::Custom { text } => {
            format!("The user typed their own answer: {text}")
        }
        UserQuestionAnswer::Dismissed => "The user dismissed the question without answering. \
             Do not assume an answer. Continue with what is safe, or ask again in plain text."
            .to_string(),
    }
}

#[async_trait]
impl Tool for AskUserTool {
    fn name(&self) -> &str {
        ASK_USER_NAME
    }

    fn description(&self) -> &str {
        "Ask the user to pick an answer in an arrow-key picker and wait for their choice."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "question": {"type": "string", "description": "Use instead of a numbered list when the user must choose before you continue."},
                "options": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_OPTIONS,
                    "description": "Answers in display order. Put a recommended answer first.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "label": {"type": "string", "description": "Short answer text."},
                            "description": {"type": "string", "description": "Optional one-line detail."}
                        },
                        "required": ["label"]
                    }
                },
                "allow_custom": {"type": "boolean", "description": "Offer a typed free-text answer. Default true."},
                "intent": super::intent_schema_property()
            },
            "required": ["question", "options"]
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let input: Input = serde_json::from_value(input)?;
        let question = input.question.trim().to_string();
        if question.is_empty() {
            bail!("question must not be empty");
        }
        let options = normalize_options(input.options)?;
        let no_client = || {
            anyhow!(
                "No interactive client is attached to answer questions. \
                 Ask the question in your reply as a short numbered list instead."
            )
        };
        let tx = ctx.stdin_request_tx.as_ref().ok_or_else(no_client)?;
        let (response_tx, response_rx) = tokio::sync::oneshot::channel();
        let request_id = format!(
            "{ASK_USER_NAME}-{}-{:016x}",
            ctx.tool_call_id,
            rand::random::<u64>()
        );
        tx.send(StdinInputRequest {
            request_id,
            prompt: question,
            is_password: false,
            options: options.clone(),
            allow_custom: input.allow_custom,
            response_tx,
        })
        .map_err(|_| no_client())?;

        let raw = match tokio::time::timeout(self.timeout, response_rx).await {
            Ok(Ok(raw)) => raw,
            Ok(Err(_)) => bail!(
                "The client disconnected before answering. Ask the question in plain text instead."
            ),
            Err(_) => bail!(
                "No answer within {} minutes. Ask the question in plain text instead.",
                self.timeout.as_secs() / 60
            ),
        };
        let mut answer = UserQuestionAnswer::decode(&raw);
        if let UserQuestionAnswer::Choice { index, .. } = &answer
            && *index >= options.len()
        {
            answer = UserQuestionAnswer::Dismissed;
        }
        if let UserQuestionAnswer::Custom { .. } = &answer
            && !input.allow_custom
        {
            answer = UserQuestionAnswer::Dismissed;
        }
        let mut output = ToolOutput::new(describe_answer(&answer, &options));
        output.metadata = Some(json!({ "answer": answer }));
        Ok(output)
    }
}

#[cfg(test)]
#[path = "ask_user_tests.rs"]
mod tests;
