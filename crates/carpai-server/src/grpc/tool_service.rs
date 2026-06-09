//! Tool execution RPC handler — backed by built-in tool registry

use crate::grpc::carpai::tool::{
    tool_service_server::{ToolService, ToolServiceServer},
    ExecuteToolRequest, ExecuteToolResponse, ListToolsRequest,
    ListToolsResponse, GetToolDefinitionRequest, ToolDefinition,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tonic::{Request, Response, Status};
use tracing::{info, warn};

use crate::observability::tracing::trace_mcp_tool;

/// Built-in tool definition
#[derive(Debug, Clone)]
struct BuiltinTool {
    name: String,
    description: String,
    input_schema: serde_json::Value,
}

/// Execute a tool command and return result
async fn execute_builtin(tool_name: &str, _args: &serde_json::Value) -> Result<String, String> {
    match tool_name {
        "bash" | "read" | "write" | "grep" => {
            Ok(format!("Tool '{}' acknowledged (sandbox mode)", tool_name))
        }
        "echo" => Ok("OK".into()),
        _ => Err(format!("Unknown tool: {}", tool_name)),
    }
}

/// Pre-registered built-in tool catalog
fn builtin_tools() -> Vec<BuiltinTool> {
    vec![
        BuiltinTool {
            name: "bash".into(),
            description: "Execute a shell command".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}),
        },
        BuiltinTool {
            name: "read".into(),
            description: "Read a file from the local filesystem".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"file_path":{"type":"string"}},"required":["file_path"]}),
        },
        BuiltinTool {
            name: "write".into(),
            description: "Write a file to the local filesystem".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"file_path":{"type":"string"},"content":{"type":"string"}},"required":["file_path","content"]}),
        },
        BuiltinTool {
            name: "grep".into(),
            description: "Search for a pattern in files".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string","default":"."}},"required":["pattern"]}),
        },
        BuiltinTool {
            name: "echo".into(),
            description: "Echo back a message (test tool)".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"message":{"type":"string"}},"required":["message"]}),
        },
    ]
}

#[derive(Clone)]
pub struct ToolServiceImpl {
    tools: Arc<RwLock<HashMap<String, BuiltinTool>>>,
}

impl ToolServiceImpl {
    pub fn new() -> Self {
        let mut map = HashMap::new();
        for t in builtin_tools() {
            map.insert(t.name.clone(), t);
        }
        Self { tools: Arc::new(RwLock::new(map)) }
    }

    pub fn register(&self, name: &str, description: &str, schema: serde_json::Value) {
        let mut tools = self.tools.blocking_write();
        tools.insert(name.into(), BuiltinTool {
            name: name.into(),
            description: description.into(),
            input_schema: schema,
        });
    }
}

#[tonic::async_trait]
impl ToolService for ToolServiceImpl {
    async fn execute_tool(
        &self,
        request: Request<ExecuteToolRequest>,
    ) -> Result<Response<ExecuteToolResponse>, Status> {
        let req = request.into_inner();
        let _span = trace_mcp_tool("tool", &req.tool_name);
        let tools = self.tools.read().await;

        if !tools.contains_key(&req.tool_name) {
            warn!("Unknown tool requested: {}", req.tool_name);
            return Err(Status::not_found(format!(
                "Tool '{}' not registered", req.tool_name
            )));
        }

        let args: serde_json::Value = serde_json::from_str(&req.arguments).unwrap_or(serde_json::Value::Null);
        match execute_builtin(&req.tool_name, &args).await {
            Ok(output) => {
                info!("Tool '{}' executed successfully", req.tool_name);
                Ok(Response::new(ExecuteToolResponse {
                    success: true,
                    output,
                    error: None,
                    duration_ms: 0,
                    metadata: std::collections::HashMap::new(),
                }))
            }
            Err(e) => {
                warn!("Tool '{}' execution failed: {}", req.tool_name, e);
                Ok(Response::new(ExecuteToolResponse {
                    success: false,
                    output: e.clone(),
                    error: Some(e),
                    duration_ms: 0,
                    metadata: std::collections::HashMap::from([("error".to_string(), e.to_string())]),
                }))
            }
        }
    }

    async fn list_tools(
        &self,
        _request: Request<ListToolsRequest>,
    ) -> Result<Response<ListToolsResponse>, Status> {
        let tools = self.tools.read().await;
        let definitions: Vec<ToolDefinition> = tools
            .values()
            .map(|t| ToolDefinition {
                name: t.name.clone(),
                description: t.description.clone(),
                schema: t.input_schema.to_string(),
                category: String::new(),
                requires_approval: false,
                tags: Vec::new(),
            })
            .collect();

        info!("ListTools: {} tools registered", definitions.len());
        Ok(Response::new(ListToolsResponse {
            tools: definitions,
        }))
    }

    async fn get_tool_definition(
        &self,
        request: Request<GetToolDefinitionRequest>,
    ) -> Result<Response<ToolDefinition>, Status> {
        let req = request.into_inner();
        let tools = self.tools.read().await;

        match tools.get(&req.tool_name) {
            Some(t) => Ok(Response::new(ToolDefinition {
                name: t.name.clone(),
                description: t.description.clone(),
                schema: t.input_schema.to_string(),
                category: String::new(),
                requires_approval: false,
                tags: Vec::new(),
            })),
            None => Err(Status::not_found(format!(
                "Tool '{}' not found", req.tool_name
            ))),
        }
    }
}

pub fn create_tool_service() -> ToolServiceServer<ToolServiceImpl> {
    ToolServiceServer::new(ToolServiceImpl::new())
}
