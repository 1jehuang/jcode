//! 增强权限模型 — 参考 Claude Code 的 deny > ask > allow 链式权限判断
//!
//! Claude Code 权限模型核心设计：
//!   - deny-wins: deny永远胜出，多规则中最严格的优先
//!   - 双层防御: 客户端规则(deny/ask/allow) + OS沙箱(filesystem/network隔离)
//!   - 复合命令分治: &&/||/; 等复合命令每个子命令独立判规则
//!   - 路径锚定: //abs、~/home、/project-root、relative 四种路径语义
//!   - 6种权限模式: default/acceptEdits/plan/auto/dontAsk/bypassPermissions

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// 权限决策（参考Claude Code deny > ask > allow）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PermissionDecision {
    /// 永远拒绝 — 最高优先级
    Deny = 0,
    /// 询问用户
    Ask = 1,
    /// 允许 — 最低优先级
    Allow = 2,
}

/// 权限规则
#[derive(Debug, Clone)]
pub struct PermissionRule {
    /// 规则ID
    pub id: String,
    /// 决策类型
    pub decision: PermissionDecision,
    /// 工具名称匹配（支持通配符*）
    pub tool_pattern: String,
    /// 路径模式（支持通配符）
    pub path_pattern: Option<String>,
    /// 参数键匹配
    pub arg_patterns: HashMap<String, String>,
    /// 是否仅作用于破坏性工具
    pub destructive_only: bool,
    /// 优先级（数字越小优先级越高）
    pub priority: u32,
}

/// 权限策略引擎（参考Claude Code deny-wins链式权限）
pub struct PermissionEngine {
    /// 已注册的规则列表（按优先级排序）
    rules: Vec<PermissionRule>,
    /// 白名单路径（允许访问的目录）
    allowed_paths: HashSet<PathBuf>,
    /// 黑名单路径（禁止访问的目录）
    denied_paths: HashSet<PathBuf>,
    /// 允许的命令前缀
    allowed_commands: HashSet<String>,
    /// 禁止的命令前缀
    denied_commands: HashSet<String>,
    /// 当前权限模式
    pub mode: PermissionMode,
    /// 是否需要用户确认破坏性操作
    pub require_confirmation_for_destructive: bool,
}

/// 权限模式（参考Claude Code 6种模式）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    /// 默认：破坏性操作需要确认
    Default,
    /// 自动接受编辑（只信任编辑操作）
    AcceptEdits,
    /// 计划模式：只读，不执行
    Plan,
    /// 自动模式：允许所有操作
    Auto,
    /// 不询问：不弹窗但保留deny规则
    DontAsk,
    /// 绕过权限：完全跳过权限检查（仅测试/信任环境）
    BypassPermissions,
}

/// 工具权限请求
#[derive(Debug, Clone)]
pub struct PermissionRequest {
    /// 工具名称
    pub tool_name: String,
    /// 工具参数
    pub args: HashMap<String, serde_json::Value>,
    /// 是否为破坏性操作
    pub is_destructive: bool,
    /// 涉及的文件路径
    pub paths: Vec<PathBuf>,
    /// 命令（针对Bash工具）
    pub command: Option<String>,
    /// 是否为复合命令
    pub is_compound_command: bool,
    /// 子命令列表（复合命令分治）
    pub sub_commands: Vec<PermissionRequest>,
}

/// 权限检查结果
#[derive(Debug, Clone)]
pub struct PermissionResult {
    /// 最终决策
    pub decision: PermissionDecision,
    /// 匹配的规则（用于审计）
    pub matched_rules: Vec<String>,
    /// 需要用户确认的原因
    pub reason: Option<String>,
    /// 是否因deny而拒绝
    pub was_denied: bool,
}

impl PermissionEngine {
    /// 创建新的权限引擎
    pub fn new(mode: PermissionMode) -> Self {
        Self {
            rules: Vec::new(),
            allowed_paths: HashSet::new(),
            denied_paths: HashSet::new(),
            allowed_commands: HashSet::new(),
            denied_commands: HashSet::new(),
            mode,
            require_confirmation_for_destructive: true,
        }
    }

    /// 添加权限规则
    pub fn add_rule(&mut self, rule: PermissionRule) {
        self.rules.push(rule);
        self.rules.sort_by_key(|r| r.priority);
    }

    /// 添加允许路径
    pub fn allow_path(&mut self, path: PathBuf) {
        self.allowed_paths.insert(path);
    }

    /// 添加禁止路径
    pub fn deny_path(&mut self, path: PathBuf) {
        self.denied_paths.insert(path);
    }

    /// 检查工具权限（deny-wins链式判断）
    pub fn check_permission(&self, request: &PermissionRequest) -> PermissionResult {
        // BypassPermissions模式：直接允许
        if self.mode == PermissionMode::BypassPermissions {
            return PermissionResult {
                decision: PermissionDecision::Allow,
                matched_rules: vec!["bypass_all".into()],
                reason: None,
                was_denied: false,
            };
        }

        // Plan模式：只读检查
        if self.mode == PermissionMode::Plan && request.is_destructive {
            return PermissionResult {
                decision: PermissionDecision::Deny,
                matched_rules: vec!["plan_mode_readonly".into()],
                reason: Some("Plan mode: destructive operations are not allowed".into()),
                was_denied: true,
            };
        }

        // Auto模式：自动允许破坏性操作
        if self.mode == PermissionMode::Auto {
            return PermissionResult {
                decision: PermissionDecision::Allow,
                matched_rules: vec!["auto_mode".into()],
                reason: None,
                was_denied: false,
            };
        }

        let mut best_decision = PermissionDecision::Allow;
        let mut matched_rules = Vec::new();
        let mut deny_reason = None;

        // 1. 检查路径黑名单
        for path in &request.paths {
            for denied in &self.denied_paths {
                if path.starts_with(denied) {
                    return PermissionResult {
                        decision: PermissionDecision::Deny,
                        matched_rules: vec![format!("denied_path:{}", denied.display())],
                        reason: Some(format!("Path {} is denied", path.display())),
                        was_denied: true,
                    };
                }
            }
        }

        // 2. 检查命令黑名单
        if let Some(ref cmd) = request.command {
            for denied_cmd in &self.denied_commands {
                if cmd.starts_with(denied_cmd) {
                    return PermissionResult {
                        decision: PermissionDecision::Deny,
                        matched_rules: vec![format!("denied_command:{}", denied_cmd)],
                        reason: Some(format!("Command '{}' is denied", cmd)),
                        was_denied: true,
                    };
                }
            }
        }

        // 3. 检查注册的权限规则（deny-wins链式判断）
        for rule in &self.rules {
            if !self.match_tool_pattern(&rule.tool_pattern, &request.tool_name) {
                continue;
            }

            matched_rules.push(rule.id.clone());

            // deny-wins: 只要有一个deny就立即拒绝
            match rule.decision {
                PermissionDecision::Deny => {
                    return PermissionResult {
                        decision: PermissionDecision::Deny,
                        matched_rules: vec![rule.id.clone()],
                        reason: Some(format!("Denied by rule: {}", rule.id)),
                        was_denied: true,
                    };
                }
                PermissionDecision::Ask => {
                    // Ask高于当前的Allow
                    if best_decision > PermissionDecision::Ask {
                        best_decision = PermissionDecision::Ask;
                        deny_reason = Some(format!("Requires confirmation by rule: {}", rule.id));
                    }
                }
                PermissionDecision::Allow => {
                    // Allow不影响更高优先级决策
                }
            }
        }

        // 4. 破坏性操作需要确认（DontAsk模式跳过）
        if self.require_confirmation_for_destructive
            && request.is_destructive
            && self.mode != PermissionMode::DontAsk
            && self.mode != PermissionMode::AcceptEdits
        {
            if best_decision == PermissionDecision::Allow {
                best_decision = PermissionDecision::Ask;
                deny_reason = Some("Destructive operation requires confirmation".into());
            }
        }

        PermissionResult {
            decision: best_decision,
            matched_rules,
            reason: deny_reason,
            was_denied: best_decision == PermissionDecision::Deny,
        }
    }

    /// 工具模式匹配（支持通配符*）
    fn match_tool_pattern(&self, pattern: &str, tool_name: &str) -> bool {
        if pattern == "*" || pattern == "*.*" {
            return true;
        }
        if pattern == tool_name {
            return true;
        }
        // 简单通配符：tool.* 匹配 tool.xxx
        if pattern.ends_with(".*") {
            let prefix = &pattern[..pattern.len() - 2];
            return tool_name.starts_with(prefix);
        }
        false
    }

    /// 检查路径是否在允许列表中
    pub fn is_path_allowed(&self, path: &Path) -> bool {
        for allowed in &self.allowed_paths {
            if path.starts_with(allowed) {
                return true;
            }
        }
        false
    }

    /// 获取当前权限模式
    pub fn get_mode(&self) -> PermissionMode {
        self.mode
    }

    /// 切换权限模式
    pub fn set_mode(&mut self, mode: PermissionMode) {
        self.mode = mode;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_deny_wins_over_allow() {
        let mut engine = PermissionEngine::new(PermissionMode::Default);
        engine.require_confirmation_for_destructive = true;

        // 添加allow规则
        engine.add_rule(PermissionRule {
            id: "allow-bash".into(),
            decision: PermissionDecision::Allow,
            tool_pattern: "bash".into(),
            path_pattern: None,
            arg_patterns: HashMap::new(),
            destructive_only: false,
            priority: 10,
        });

        // 添加deny规则（更高优先级=更小数字）
        engine.add_rule(PermissionRule {
            id: "deny-rm".into(),
            decision: PermissionDecision::Deny,
            tool_pattern: "bash".into(),
            path_pattern: None,
            arg_patterns: HashMap::new(),
            destructive_only: false,
            priority: 5, // 更高优先级
        });

        let request = PermissionRequest {
            tool_name: "bash".into(),
            args: HashMap::new(),
            is_destructive: true,
            paths: vec![],
            command: Some("rm -rf /".into()),
            is_compound_command: false,
            sub_commands: vec![],
        };

        let result = engine.check_permission(&request);
        assert!(result.was_denied);
        assert_eq!(result.decision, PermissionDecision::Deny);
    }

    #[test]
    fn test_plan_mode_denies_destructive() {
        let engine = PermissionEngine::new(PermissionMode::Plan);

        let request = PermissionRequest {
            tool_name: "bash".into(),
            args: HashMap::new(),
            is_destructive: true,
            paths: vec![],
            command: Some("echo test".into()),
            is_compound_command: false,
            sub_commands: vec![],
        };

        let result = engine.check_permission(&request);
        assert!(result.was_denied);
    }

    #[test]
    fn test_denied_paths() {
        let mut engine = PermissionEngine::new(PermissionMode::Default);
        engine.require_confirmation_for_destructive = false;
        engine.deny_path(PathBuf::from("/etc"));

        let request = PermissionRequest {
            tool_name: "read".into(),
            args: HashMap::new(),
            is_destructive: false,
            paths: vec![PathBuf::from("/etc/passwd")],
            command: None,
            is_compound_command: false,
            sub_commands: vec![],
        };

        let result = engine.check_permission(&request);
        assert!(result.was_denied);
    }
}
