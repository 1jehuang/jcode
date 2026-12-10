//! `fold_expand`: recover the original behind a folded tool-output ref.
//!
//! With `features.output_folding` enabled, large tool results are folded once,
//! at capture time, before entering session history, and the folded text cites
//! a ref id pointing at the stored original. This tool is the sanctioned way
//! for the model to read that original back.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use super::{Registry, Tool, ToolContext, ToolOutput};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

pub struct FoldExpandTool;

/// One-line registration hook for Registry::default so tool/mod.rs stays lean.
pub(super) fn register(
    tools: &mut HashMap<String, Arc<dyn Tool>>,
    timings: &mut Vec<(String, u128)>,
) {
    let start = Instant::now();
    let name = FoldExpandTool.name();
    Registry::insert_tool(tools, name, FoldExpandTool::new());
    timings.push((name.to_string(), start.elapsed().as_millis()));
}

impl FoldExpandTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for FoldExpandTool {
    fn name(&self) -> &str {
        "fold_expand"
    }

    fn description(&self) -> &str {
        "Return the original tool output behind a fold ref. When jcode folds a \
         large tool result, the stored text ends with a line like \
         '[folded <ref_id> (original N bytes). Use the fold_expand tool with ref \
         <ref_id> to recover the full output.]'; pass that ref_id here to read \
         the original content back (capped at 512 KiB)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "intent": super::intent_schema_property(),
                "ref": {
                    "type": "string",
                    "description": "The fold ref id cited in a folded tool output, e.g. 'a1b2c3d4e5f60789-1234.txt'."
                }
            },
            "required": ["ref"]
        })
    }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(rename = "ref")]
            ref_id: String,
        }
        let raw: Raw = serde_json::from_value(input)
            .map_err(|err| anyhow!("invalid fold_expand input: {err}"))?;
        let text = crate::folding::expand_ref(&raw.ref_id).ok_or_else(|| {
            anyhow!(
                "no folded content found for ref '{}'. The ref must come from a folded \
                 tool output, and output folding must be enabled on the daemon that \
                 produced it.",
                raw.ref_id
            )
        })?;
        Ok(ToolOutput::new(text).with_title("fold_expand"))
    }
}
