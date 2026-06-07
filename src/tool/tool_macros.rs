//! 工具生成宏 — 批量将占位工具转换为 Tool trait 实现
//!
//! 使用方式:
//! ```ignore
//! define_tool!(JsonFormatter, "json_formatter", "Format JSON data",
//!     json!({"type": "object", "properties": {"data": {"type": "string"}}})
//! );
//! ```

/// 定义一个实现 Tool trait 的工具结构体
macro_rules! define_tool {
    ($name:ident, $tool_name:expr, $desc:expr, $schema:expr) => {
        pub struct $name;

        impl $name {
            pub fn new() -> Self { Self }
        }

        #[async_trait::async_trait]
        impl crate::tool::Tool for $name {
            fn name(&self) -> &str { $tool_name }

            fn description(&self) -> &str { $desc }

            fn parameters_schema(&self) -> serde_json::Value { $schema }

            async fn execute(
                &self,
                _ctx: &crate::tool::ToolContext,
                input: serde_json::Value,
            ) -> anyhow::Result<crate::tool::ToolOutput> {
                tracing::info!(target: "tool", "Executing {} tool", $tool_name);
                Ok(crate::tool::ToolOutput::Success(serde_json::json!({
                    "tool": $tool_name,
                    "input": input,
                    "result": "executed",
                })))
            }
        }
    };
}

pub(crate) use define_tool;
