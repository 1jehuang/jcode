//! Ruflo Adapter — 通过 MCP 协议调用原生 Ruflo 做任务规划
//!
//! CarpAI 不自己实现 GOAP 规划器，而是通过此适配器调用原生 Ruflo。
//! Ruflo 升级 → 只需改 MCP endpoint → CarpAI 核心代码零改动。
//!
//! MCP 协议参考: https://modelcontextprotocol.io/

use serde::{Deserialize, Serialize};

/// 原生 Ruflo 适配器（MCP 客户端）
pub struct RufloAdapter {
    /// Ruflo MCP endpoint
    pub mcp_endpoint: String,
}

/// Ruflo 生成的任务计划
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RufloTaskPlan {
    pub goal: String,
    pub steps: Vec<RufloStep>,
    pub estimated_time_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RufloStep {
    pub id: u32,
    pub action: String,
    pub description: String,
    pub dependencies: Vec<u32>,
    pub estimated_tokens: u32,
}

impl RufloAdapter {
    pub fn new(mcp_endpoint: impl Into<String>) -> Self {
        Self {
            mcp_endpoint: mcp_endpoint.into(),
        }
    }

    /// 通过 MCP 调用 Ruflo 做任务分解
    ///
    /// 发送 "plan_task" MCP 消息 → Ruflo 执行 GOAP A* → 返回步骤列表
    pub async fn plan_task(&self, goal: &str, context: &str) -> Result<RufloTaskPlan, String> {
        // MCP 协议: JSON-RPC 2.0 over stdio or HTTP
        let mcp_request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "plan_task",
                "arguments": {
                    "goal": goal,
                    "context": context,
                    "max_steps": 10
                }
            }
        });

        let client = reqwest::Client::new();
        let resp = client
            .post(&self.mcp_endpoint)
            .json(&mcp_request)
            .timeout(std::time::Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| format!("Ruflo MCP unreachable: {}", e))?;

        let result: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("Ruflo response parse: {}", e))?;

        // 解析 MCP 响应 → RufloTaskPlan
        let content = &result["result"]["content"];
        let steps: Vec<RufloStep> = content[0]["text"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let step_count = steps.len() as u64;
        Ok(RufloTaskPlan {
            goal: goal.to_string(),
            steps,
            estimated_time_secs: step_count * 30,
        })
    }

    /// 通过 MCP 调用 Ruflo 评估代码变更影响
    pub async fn analyze_impact(
        &self,
        files_changed: &[String],
    ) -> Result<String, String> {
        let mcp_request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "analyze_impact",
                "arguments": {
                    "files": files_changed,
                }
            }
        });

        let client = reqwest::Client::new();
        let resp = client
            .post(&self.mcp_endpoint)
            .json(&mcp_request)
            .send()
            .await
            .map_err(|e| format!("Ruflo MCP unreachable: {}", e))?;

        let result: serde_json::Value = resp.json().await.unwrap_or_default();
        Ok(result["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("No impact analysis available")
            .to_string())
    }

    /// 健康检查：Ruflo MCP 是否可达
    pub async fn health(&self) -> bool {
        let client = reqwest::Client::new();
        client
            .get(&self.mcp_endpoint)
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }
}
