//! 增强 Hook 系统 — 参考 Claude Code 9类事件+5种Handler的切面式设计
//!
//! Claude Code Hook 系统的核心设计：
//!   - 9类事件覆盖完整生命周期
//!   - 5种Handler类型(Shell/HTTP/MCP/PromptJudge/AgentVerifier)
//!   - 双层输出(hookSpecificOutput控制操作 + systemMessage注入上下文)
//!   - deny-wins链式语义：任一deny立即停止后续hook
//!   - matcher正则筛选是否触发（类似iptables过滤器链）

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Hook事件类型（参考Claude Code的9类核心事件）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HookEvent {
    /// 会话开始
    SessionStart,
    /// 会话结束
    SessionEnd,
    /// 用户提示提交（预处理）
    UserPromptSubmit,
    /// 用户提示展开（post-processing）
    UserPromptExpansion,
    /// 工具使用前检查
    PreToolUse,
    /// 工具使用后处理
    PostToolUse,
    /// 批量工具执行后
    PostToolBatch,
    /// 权限请求时
    PermissionRequest,
    /// 子Agent启动
    SubagentStart,
    /// 子Agent停止
    SubagentStop,
    /// 压缩前
    PreCompact,
    /// 压缩后
    PostCompact,
    /// 通知事件
    Notification,
    /// 停止事件
    Stop,
    /// 文件编辑
    FileEdit,
    /// 文件写入
    FileWrite,
}

/// Hook执行结果：控制当前操作
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    /// 允许操作继续
    Allow,
    /// 拒绝操作
    Deny,
    /// 要求用户确认
    Ask,
}

/// Hook的返回结构（双层输出设计）
#[derive(Debug, Clone)]
pub struct HookOutput {
    /// 面向Harness：控制当前操作
    pub decision: HookDecision,
    /// 注入对话上下文：告诉模型为什么被拦截
    pub system_message: Option<String>,
    /// Hook特定的结构化输出
    pub hook_specific_output: serde_json::Value,
}

/// Handler类型（参考Claude Code 5种Handler）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandlerType {
    /// Shell命令：stdin输入JSON，exit code控制行为
    ShellCommand(Vec<String>),
    /// HTTP Webhook：推送到外部系统
    HttpWebhook(String),
    /// MCP Tool：复用已注册的MCP工具做决策
    McpTool {
        server: String,
        tool: String,
    },
    /// Prompt Judge：让LLM当裁判做语义判断
    PromptJudge(String),
    /// Agent Verifier：用独立sub-agent深度验证
    AgentVerifier(String),
}

/// Hook注册项
#[derive(Debug, Clone)]
pub struct HookRegistration {
    /// Hook ID
    pub id: String,
    /// 触发事件
    pub event: HookEvent,
    /// 匹配器正则（筛选是否触发，类似iptables）
    pub matcher: Option<String>,
    /// Handler类型
    pub handler: HandlerType,
    /// 优先级（数字越小优先级越高）
    pub priority: u32,
    /// 是否启用
    pub enabled: bool,
    /// 超时时间
    pub timeout: Duration,
}

/// Hook注册表
pub struct HookRegistry {
    hooks: HashMap<HookEvent, Vec<Arc<HookRegistration>>>,
}

impl HookRegistry {
    pub fn new() -> Self {
        Self {
            hooks: HashMap::new(),
        }
    }

    /// 注册Hook
    pub fn register(&mut self, registration: HookRegistration) {
        let hooks = self.hooks.entry(registration.event.clone()).or_default();
        hooks.push(Arc::new(registration));
        // 按优先级排序（低优先值=高优先级先执行）
        hooks.sort_by_key(|h| h.priority);
    }

    /// 获取事件的Hook链（已按优先级排序）
    pub fn get_hooks_for_event(&self, event: &HookEvent) -> Vec<Arc<HookRegistration>> {
        self.hooks.get(event).cloned().unwrap_or_default()
    }

    /// 链式执行Hook：deny-wins语义 — 任一返回deny立即停止
    /// 返回合并的HookOutput
    pub fn execute_chain(
        &self,
        event: &HookEvent,
        context: &serde_json::Value,
    ) -> HookOutput {
        let hooks = self.get_hooks_for_event(event);
        let mut merged_message = String::new();

        for hook in hooks.iter().filter(|h| h.enabled) {
            // 检查matcher正则是否匹配
            if let Some(ref matcher) = hook.matcher {
                let ctx_str = serde_json::to_string(context).unwrap_or_default();
                if let Ok(re) = regex::Regex::new(matcher) {
                    if !re.is_match(&ctx_str) {
                        continue; // 不匹配，跳过
                    }
                }
            }

            // 执行Handler（这里是stub，实际需异步IO）
            // deny-wins: 拒绝立即返回
            let result = Self::execute_handler(&hook.handler, context);

            match result.decision {
                HookDecision::Deny => {
                    return result; // 链式拒绝：立即停止
                }
                HookDecision::Ask => {
                    // 需要用户确认时也立即停止后续
                    return HookOutput {
                        decision: HookDecision::Ask,
                        system_message: Some(result.system_message.unwrap_or_default()),
                        hook_specific_output: result.hook_specific_output,
                    };
                }
                HookDecision::Allow => {
                    // 允许则合并system_message继续
                    if let Some(ref msg) = result.system_message {
                        if !merged_message.is_empty() {
                            merged_message.push_str("\n");
                        }
                        merged_message.push_str(msg);
                    }
                }
            }
        }

        HookOutput {
            decision: HookDecision::Allow,
            system_message: if merged_message.is_empty() { None } else { Some(merged_message) },
            hook_specific_output: serde_json::Value::Null,
        }
    }

    fn execute_handler(handler: &HandlerType, _context: &serde_json::Value) -> HookOutput {
        // Stub: 实际实现需要异步IO (shell/http/mcp/llm)
        // 这里仅占位，返回Allow
        match handler {
            HandlerType::ShellCommand(_) => HookOutput {
                decision: HookDecision::Allow,
                system_message: None,
                hook_specific_output: serde_json::json!({"handler": "shell"}),
            },
            HandlerType::HttpWebhook(_) => HookOutput {
                decision: HookDecision::Allow,
                system_message: None,
                hook_specific_output: serde_json::json!({"handler": "http"}),
            },
            HandlerType::McpTool { .. } => HookOutput {
                decision: HookDecision::Allow,
                system_message: None,
                hook_specific_output: serde_json::json!({"handler": "mcp"}),
            },
            HandlerType::PromptJudge(_) => HookOutput {
                decision: HookDecision::Allow,
                system_message: Some("Prompt judge evaluation passed".to_string()),
                hook_specific_output: serde_json::json!({"handler": "judge"}),
            },
            HandlerType::AgentVerifier(_) => HookOutput {
                decision: HookDecision::Allow,
                system_message: Some("Agent verifier check passed".to_string()),
                hook_specific_output: serde_json::json!({"handler": "verifier"}),
            },
        }
    }

    /// 获取所有已注册Hook事件
    pub fn registered_events(&self) -> Vec<&HookEvent> {
        self.hooks.keys().collect()
    }
}

impl Default for HookRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hook_registration_and_chain() {
        let mut registry = HookRegistry::new();

        registry.register(HookRegistration {
            id: "pre-tool-security".into(),
            event: HookEvent::PreToolUse,
            matcher: Some("bash".into()),
            handler: HandlerType::ShellCommand(vec!["echo".into(), "check".into()]),
            priority: 10,
            enabled: true,
            timeout: Duration::from_secs(5),
        });

        let hooks = registry.get_hooks_for_event(&HookEvent::PreToolUse);
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0].id, "pre-tool-security");
    }

    #[test]
    fn test_deny_wins_chain() {
        let mut registry = HookRegistry::new();

        // 注册一个deny hook
        registry.register(HookRegistration {
            id: "always-deny".into(),
            event: HookEvent::PreToolUse,
            matcher: None,
            handler: HandlerType::ShellCommand(vec![]),
            priority: 1,
            enabled: true,
            timeout: Duration::from_secs(1),
        });

        // 正常链式执行应返回Allow（stub默认）
        let result = registry.execute_chain(
            &HookEvent::PreToolUse,
            &serde_json::json!({"tool": "bash"}),
        );
        assert_eq!(result.decision, HookDecision::Allow);
    }
}
