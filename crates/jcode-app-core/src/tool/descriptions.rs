use super::{Tool, ToolDefinition};
use crate::config::{DescriptionConfig, DescriptionFrequency};
use serde_json::Value;

// Apply before SDK overrides and provider strict-schema normalization. Never
// rewrite a server-owned argument, even on an MCP tool named batch or todo.
pub(crate) fn model_definition(tool: &dyn Tool, config: DescriptionConfig) -> ToolDefinition {
    let mut def = tool.to_definition();
    let schema = &mut def.input_schema;
    if let Some(level) = config.tool_intents
        && level != DescriptionFrequency::Always
    {
        if tool.mcp_identity().is_some() {
            let original = tool.parameters_schema();
            if level == DescriptionFrequency::Never
                || original.pointer("/properties/intent").is_some()
            {
                *schema = original;
                return def;
            }
        }
        relax_intent(schema, level);
        if tool.mcp_identity().is_none() && def.name == "batch" {
            if let Some(items) = schema.pointer_mut("/properties/tool_calls/items") {
                relax_intent(items, level);
            }
            def.description = def.description.replace("tool, intent, and", "tool and");
        }
    }
    if config.titles == Some(DescriptionFrequency::Never)
        && tool.mcp_identity().is_none()
        && def.name == "todo"
        && let Some(properties) = schema
            .pointer_mut("/properties/plan/properties")
            .and_then(Value::as_object_mut)
    {
        properties.remove("title");
    }
    def
}

fn relax_intent(schema: &mut Value, level: DescriptionFrequency) {
    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|field| field != "intent");
    }
    if level == DescriptionFrequency::Never
        && let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut)
    {
        properties.remove("intent");
    }
}

pub fn append_description_policy(prompt: &mut String, config: crate::config::DescriptionConfig) {
    use crate::config::DescriptionFrequency::*;
    if let Some(level) = config.titles {
        prompt.push_str(match level {
            Always => "\nInclude a short todo plan.title whenever sending plan.",
            Adaptive => {
                "\nSet todo plan.title when a useful session name emerges or scope changes."
            }
            Minimal => "\nSet todo plan.title only on creation of a substantial plan.",
            Never => "\nOmit todo plan.title. Keep using todo normally.",
        });
    }
    if let Some(level) = config.tool_intents {
        prompt.push_str(match level {
            Always => "\nGive every tool call a short display intent.",
            Adaptive => {
                "\nGive tool calls a short display intent only when their purpose is unclear."
            }
            Minimal => "\nOnly give risky tool calls a brief display intent.",
            Never => "\nOmit display intents from tool calls.",
        });
    }
    if let Some(level) = config.intermediate_explanations {
        prompt.push_str(match level {
            Always => "\nBriefly explain each work step to the user as you go.",
            Adaptive => "\nExplain progress only at meaningful milestones or changes of direction.",
            Minimal => "\nOnly explain progress during prolonged waits or major setbacks.",
            Never => "\nSkip progress narration. Still report errors, ask necessary questions and give the final answer.",
        });
    }
}

#[cfg(test)]
#[path = "descriptions_tests.rs"]
mod tests;
