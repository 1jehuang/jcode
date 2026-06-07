//! 安全护栏 — 对标 gstack /freeze /careful /guard
//!
//! gstack 模式:          CarpAI 实现:
//!   /freeze src/  →     SafetyGuard.freeze_dir("src/")  运行时动态锁定目录
//!   /careful     →     SafetyGuard.require_careful(true) 危险命令前二次确认
//!   /guard       →     freeze + careful 同时开启

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

/// 全局安全护栏单例
static GUARD: OnceLock<SafetyGuard> = OnceLock::new();

pub fn global() -> &'static SafetyGuard {
    GUARD.get_or_init(SafetyGuard::default)
}

/// 初始化（可在 startup 中调用）
pub fn init() {
    global();
    tracing::info!("🛡 SafetyGuard initialized: /freeze + /careful + /guard");
}

/// 安全护栏状态
#[derive(Debug)]
pub struct SafetyGuard {
    /// 冻结的目录列表 — 这些目录内的文件不允许编辑/删除
    frozen_dirs: RwLock<HashSet<PathBuf>>,
    /// 是否启用"小心模式" — 危险命令前需要二次确认
    careful_mode: RwLock<bool>,
    /// 最近的危险命令确认 (session_id → 已确认的命令列表)
    confirmed: RwLock<Vec<String>>,
}

impl Default for SafetyGuard {
    fn default() -> Self {
        Self {
            frozen_dirs: RwLock::new(HashSet::new()),
            careful_mode: RwLock::new(false),
            confirmed: RwLock::new(Vec::new()),
        }
    }
}

impl SafetyGuard {
    // ── /freeze: 动态锁定目录 ──

    /// 冻结目录 — 不允许在此目录内编辑/删除文件
    pub fn freeze_dir(&self, dir: PathBuf) {
        let abs = if dir.is_absolute() { dir } else {
            std::env::current_dir().unwrap_or_default().join(dir)
        };
        let canon = abs.canonicalize().unwrap_or(abs);
        tracing::info!("❄ Frozen: {}", canon.display());
        self.frozen_dirs.write().unwrap().insert(canon);
    }

    /// 解冻目录
    pub fn unfreeze_dir(&self, dir: &PathBuf) {
        let canon = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        self.frozen_dirs.write().unwrap().remove(&canon);
        tracing::info!("🧊 Unfrozen: {}", canon.display());
    }

    /// 解冻全部
    pub fn unfreeze_all(&self) {
        self.frozen_dirs.write().unwrap().clear();
    }

    /// 检查路径是否在冻结目录内
    pub fn is_frozen(&self, path: &str) -> bool {
        let p = PathBuf::from(path);
        let check = if p.is_absolute() { p } else {
            std::env::current_dir().unwrap_or_default().join(p)
        };
        let frozen = self.frozen_dirs.read().unwrap();
        frozen.iter().any(|fd| check.starts_with(fd))
    }

    /// 获取所有冻结的目录
    pub fn frozen_dirs_list(&self) -> Vec<String> {
        self.frozen_dirs.read().unwrap()
            .iter()
            .map(|p| p.display().to_string())
            .collect()
    }

    // ── /careful: 危险命令二次确认 ──

    /// 启用小心模式
    pub fn enable_careful(&self) {
        *self.careful_mode.write().unwrap() = true;
        tracing::info!("⚠ Careful mode ON — destructive commands require confirmation");
    }

    /// 禁用小心模式
    pub fn disable_careful(&self) {
        *self.careful_mode.write().unwrap() = false;
    }

    /// 是否启用小心模式
    pub fn is_careful(&self) -> bool {
        *self.careful_mode.read().unwrap()
    }

    /// 危险命令列表
    pub fn is_destructive_cmd(&self, tool: &str) -> bool {
        matches!(tool, "bash" | "rm" | "delete" | "write" | "edit" | "git")
    }

    /// 确认危险命令
    pub fn confirm(&self, cmd: &str) {
        self.confirmed.write().unwrap().push(cmd.to_string());
    }

    /// 检查是否已确认
    pub fn is_confirmed(&self, cmd: &str) -> bool {
        self.confirmed.read().unwrap().iter().any(|c| c == cmd)
    }

    /// 重置确认列表（每个 turn 重置）
    pub fn reset_confirmations(&self) {
        self.confirmed.write().unwrap().clear();
    }

    // ── /guard: freeze + careful 同时开启 ──

    /// 启用护卫模式（冻结 + 小心）
    pub fn enable_guard(&self) {
        self.enable_careful();
        tracing::info!("🛡 Guard mode ON — freeze + careful active");
    }

    /// 禁用护卫模式
    pub fn disable_guard(&self) {
        self.disable_careful();
        self.unfreeze_all();
        tracing::info!("🛡 Guard mode OFF");
    }

    // ── 拦截检查 — Agent::execute_tool() 调用前 ──

    /// 拦截并返回拒绝原因（如果有）
    /// 返回 None = 允许执行
    pub fn intercept(&self, tool_name: &str, tool_input: &str) -> Option<String> {
        // 1. 冻结检查 — 路径在冻结目录内？
        for word in tool_input.split_whitespace() {
            if word.contains('/') || word.contains('\\') || word.ends_with(".rs") {
                if self.is_frozen(word) {
                    return Some(format!(
                        "❄ File '{}' is in a frozen directory. Use /unfreeze to allow edits.",
                        word
                    ));
                }
            }
        }

        // 2. 小心模式 — 危险命令需要确认
        if self.is_careful() && self.is_destructive_cmd(tool_name) {
            let cmd_id = format!("{}:{}", tool_name, tool_input);
            if !self.is_confirmed(&cmd_id) {
                return Some(format!(
                    "⚠ Destructive command '{}' blocked by /careful mode.\n\
                     Use /confirm or disable careful mode to proceed.",
                    tool_name
                ));
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_freeze_unfreeze() {
        let guard = SafetyGuard::default();
        guard.freeze_dir(PathBuf::from("/tmp/protected"));
        assert!(guard.is_frozen("/tmp/protected/src/main.rs"));
        assert!(!guard.is_frozen("/tmp/other/main.rs"));
        guard.unfreeze_all();
        assert!(!guard.is_frozen("/tmp/protected/src/main.rs"));
    }

    #[test]
    fn test_destructive_cmd() {
        let guard = SafetyGuard::default();
        assert!(guard.is_destructive_cmd("rm"));
        assert!(guard.is_destructive_cmd("bash"));
        assert!(!guard.is_destructive_cmd("read"));
    }

    #[test]
    fn test_careful_intercept() {
        let guard = SafetyGuard::default();
        guard.enable_careful();

        let result = guard.intercept("rm", "-rf target/");
        assert!(result.is_some());
        assert!(result.unwrap().contains("/careful"));

        guard.disable_careful();
        assert!(guard.intercept("rm", "-rf target/").is_none());
    }

    #[test]
    fn test_freeze_intercept() {
        let guard = SafetyGuard::default();
        guard.freeze_dir(PathBuf::from("/tmp/protected"));

        let result = guard.intercept("write", "/tmp/protected/secrets.rs");
        assert!(result.is_some());
        assert!(result.unwrap().contains("frozen"));
    }
}
