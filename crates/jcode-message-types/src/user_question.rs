//! Wire types for agent questions answered through the client's inline picker.
//!
//! A question travels from the `ask_user` tool to the attached client on the
//! existing stdin request channel. The client answers with a JSON-encoded
//! [`UserQuestionAnswer`] in the plain-text stdin response, so older servers
//! and clients keep their wire shape unchanged.

use serde::{Deserialize, Serialize};

/// One selectable answer shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserQuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// The user's reply to a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UserQuestionAnswer {
    /// One of the offered options, by its label and zero-based index.
    Choice { index: usize, label: String },
    /// Free text typed by the user instead of picking an option.
    Custom { text: String },
    /// The user closed the question without answering.
    Dismissed,
}

impl UserQuestionAnswer {
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"kind":"dismissed"}"#.to_string())
    }

    /// Decode a client reply. Plain text from a client that predates the
    /// structured reply is treated as a typed answer, and empty input as a
    /// dismissal.
    pub fn decode(raw: &str) -> Self {
        if let Ok(answer) = serde_json::from_str::<Self>(raw) {
            return answer;
        }
        let text = raw.trim();
        if text.is_empty() {
            Self::Dismissed
        } else {
            Self::Custom {
                text: text.to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_round_trip_through_encoding() {
        for answer in [
            UserQuestionAnswer::Choice {
                index: 2,
                label: "Move the repo \"out\"".into(),
            },
            UserQuestionAnswer::Custom {
                text: "日本語 answer\nwith a newline".into(),
            },
            UserQuestionAnswer::Dismissed,
        ] {
            assert_eq!(UserQuestionAnswer::decode(&answer.encode()), answer);
        }
    }

    #[test]
    fn legacy_plain_text_replies_decode_as_custom_or_dismissed() {
        assert_eq!(
            UserQuestionAnswer::decode("  option two \n"),
            UserQuestionAnswer::Custom {
                text: "option two".into()
            }
        );
        assert_eq!(
            UserQuestionAnswer::decode(" \n"),
            UserQuestionAnswer::Dismissed
        );
        assert_eq!(
            UserQuestionAnswer::decode(r#"{"kind":"unknown"}"#),
            UserQuestionAnswer::Custom {
                text: r#"{"kind":"unknown"}"#.into()
            }
        );
    }

    #[test]
    fn option_description_is_optional_on_the_wire() {
        let option: UserQuestionOption = serde_json::from_str(r#"{"label":"Yes"}"#).unwrap();
        assert_eq!(option.description, "");
        assert_eq!(
            serde_json::to_string(&option).unwrap(),
            r#"{"label":"Yes"}"#
        );
    }
}
