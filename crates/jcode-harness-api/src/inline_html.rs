//! Client-neutral contract for the optional inline HTML renderer. Treat the
//! source as untrusted even after validation. Never render incremental JSON.
use crate::{HistoryMessage, HistoryTool};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "inline_html";
pub const RECEIPT: &str = "Interactive preview ready.";
pub const MAX_BYTES: usize = 256 * 1024;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Document {
    pub title: String,
    pub html: String,
}

impl Document {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.title.trim().is_empty() {
            return Err("title must be a nonempty string");
        }
        if self.html.len() > MAX_BYTES {
            return Err("html exceeds 256 KiB");
        }
        if self.html.trim().is_empty() {
            return Err("html must be a nonempty string");
        }
        Ok(())
    }

    /// Decode the accumulated input after a successful ToolDone event.
    pub fn parse(input: &str) -> Option<Self> {
        match serde_json::from_str::<Self>(input) {
            Ok(document) if document.validate().is_ok() => Some(document),
            _ => None,
        }
    }
}

/// History has no separate tool error flag. Require the exact success receipt
/// and the structured call rather than trusting arbitrary transcript text.
pub fn completed_call(message: &HistoryMessage) -> Option<&HistoryTool> {
    let tool = message.tool.as_ref()?;
    (message.role == "tool" && tool.name == NAME && message.content.trim() == RECEIPT)
        .then_some(tool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_html_decodes_complete_documents_only() {
        assert!(Document::parse(r#"{"title":"Demo","html":"#).is_none());
        assert!(Document::parse(r#"{"title":"Demo","html":"  "}"#).is_none());
        let mut doc = Document {
            title: "Demo".into(),
            html: "λ".repeat(MAX_BYTES / 2),
        };
        assert_eq!(
            Document::parse(&serde_json::to_string(&doc).unwrap()).unwrap(),
            doc
        );
        doc.html.push('x');
        assert!(doc.validate().is_err());
    }
}
