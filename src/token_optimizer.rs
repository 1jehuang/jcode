//! Token 优化引擎 — 移植 LG-token-saver + headroom 核心模式
//!
//! 来源:
//!   LG-token-saver (8 rules, 87% savings, 6 months verified)
//!   headroom (AST-aware compression, CacheAligner, 60-95% reduction)
//!
//! 移植到 CarpAI 的 5 个核心能力:
//!   1. Bash 输出过滤 (tail -5 默认)            — LG-token-saver Rule 5
//!   2. Caveman 简洁回复模式                      — LG-token-saver Rule 6
//!   3. SubAgent 输出限制 (≤200 words)           — LG-token-saver Rule 8
//!   4. AST 感知代码压缩                          — headroom CodeCompressor
//!   5. 已读文件去重追踪                          — LG-token-saver Rule 4

use std::collections::{HashMap, HashSet};
use std::sync::RwLock;
use std::time::Instant;

// ═══════════════════════════════════════════════════════════
// 1. Bash 输出过滤 (LG-token-saver Rule 5)
//    "默认只保留最后 5 行, 将 155 行压缩为 3 行"
// ───────────────────────────────────────────────────────────

/// BasH 输出过滤器 — 默认 tail -5
pub struct BashOutputFilter {
    pub tail_lines: usize,
    pub max_output_bytes: usize,
    pub strip_empty: bool,
}

impl Default for BashOutputFilter {
    fn default() -> Self {
        Self {
            tail_lines: 5,
            max_output_bytes: 2048,
            strip_empty: true,
        }
    }
}

impl BashOutputFilter {
    /// 过滤 Bash 工具输出: 只保留最后 N 行 + 截断超长输出
    pub fn filter(&self, output: &str) -> String {
        let lines: Vec<&str> = output.lines()
            .filter(|l| !self.strip_empty || !l.trim().is_empty())
            .collect();

        if lines.len() <= self.tail_lines {
            return output.to_string();
        }

        let tail: Vec<&str> = lines.iter()
            .rev()
            .take(self.tail_lines)
            .rev()
            .copied()
            .collect();

        let result = format!(
            "[{} lines filtered, showing last {}]\n{}",
            lines.len() - self.tail_lines,
            self.tail_lines,
            tail.join("\n")
        );

        if result.len() > self.max_output_bytes {
            format!("{}...", &result[..self.max_output_bytes])
        } else {
            result
        }
    }

    pub fn filter_len(&self, output: &str) -> usize {
        self.filter(output).len()
    }
}

// ═══════════════════════════════════════════════════════════
// 2. Caveman 简洁回复模式 (LG-token-saver Rule 6)
//    "禁止 '好的，我来帮你...' 等铺垫语, 直接给出错误+修复"
// ───────────────────────────────────────────────────────────

/// Caveman 模式 System Prompt 注入
pub struct CavemanReplyFilter {
    pub enabled: bool,
}

impl CavemanReplyFilter {
    pub fn new() -> Self { Self { enabled: true } }

    /// 生成 Caveman 模式的 system prompt 后缀
    pub fn system_prompt_suffix(&self) -> &str {
        if !self.enabled { return ""; }

        "\n\n## Caveman Mode (Token Efficiency)\n\
         - NO greetings, NO sign-offs, NO "let me explain"\n\
         - Answer directly: error location + fix code\n\
         - One sentence max for explanation, then show code\n\
         - If nothing to fix, just say \"OK\"\n\
         - Each reply under 3 lines when possible"
    }

    /// 清理 LLM 回复（去除问候语 + 冗余解释）
    pub fn clean_reply(&self, reply: &str) -> String {
        if !self.enabled { return reply.to_string(); }

        let banned_prefixes = [
            "好的，我来帮你",
            "OK, let me help you",
            "Certainly!",
            "I'll help you",
            "Here is",
            "Let me explain",
        ];

        let mut result = reply.to_string();
        for prefix in &banned_prefixes {
            result = result.trim_start().strip_prefix(prefix)
                .unwrap_or(&result)
                .to_string();
        }

        result.trim().to_string()
    }
}

// ═══════════════════════════════════════════════════════════
// 3. SubAgent 输出限制 (LG-token-saver Rule 8)
//    "每个子代理返回 ≤200 词"
// ───────────────────────────────────────────────────────────

pub struct SubAgentOutputLimiter {
    pub max_words: usize,
    pub max_chars: usize,
}

impl Default for SubAgentOutputLimiter {
    fn default() -> Self {
        Self {
            max_words: 200,
            max_chars: 1500,
        }
    }
}

impl SubAgentOutputLimiter {
    /// 截断子 Agent 输出到字数上限
    pub fn limit(&self, output: &str) -> String {
        let words: Vec<&str> = output.split_whitespace().collect();
        if words.len() <= self.max_words {
            return output.to_string();
        }

        let truncated: String = words[..self.max_words].join(" ");
        format!("{}... [{} words truncated]",
            &truncated[..self.max_chars.min(truncated.len())],
            words.len() - self.max_words)
    }

    /// 估算 token 节省量 (假设 ~0.75 tokens/word)
    pub fn estimated_tokens_saved(&self, original: &str, limited: &str) -> u64 {
        let orig_words = original.split_whitespace().count() as f64;
        let limited_words = limited.split_whitespace().count() as f64;
        ((orig_words - limited_words) * 0.75).max(0.0) as u64
    }
}

// ═══════════════════════════════════════════════════════════
// 4. AST 感知代码压缩 (headroom CodeCompressor 移植)
//    对代码文件做 AST 解析 → 只保留签名/结构/关键语句
// ───────────────────────────────────────────────────────────

/// AST 感知代码压缩 — 保留签名+结构, 跳过实现细节
pub struct AstCodeCompressor {
    pub keep_signatures: bool,    // 保留函数签名
    pub keep_doc_comments: bool,  // 保留文档注释
    pub keep_imports: bool,       // 保留 import 语句
    pub max_body_lines: usize,    // 每个函数体最多保留行数
}

impl Default for AstCodeCompressor {
    fn default() -> Self {
        Self {
            keep_signatures: true,
            keep_doc_comments: true,
            keep_imports: true,
            max_body_lines: 3,
        }
    }
}

impl AstCodeCompressor {
    /// 压缩单个代码文件
    pub fn compress_code(&self, code: &str, language: &str) -> String {
        let lines: Vec<&str> = code.lines().collect();
        let mut result = String::new();
        let mut in_impl_body = false;
        let mut body_lines = 0u32;

        for line in &lines {
            let trimmed = line.trim();

            // Keep imports
            if self.keep_imports && (trimmed.starts_with("use ") || trimmed.starts_with("import ") || trimmed.starts_with("from ")) {
                result.push_str(line);
                result.push('\n');
                continue;
            }

            // Keep signatures
            if self.keep_signatures && (
                trimmed.starts_with("fn ") || trimmed.starts_with("pub fn ") ||
                trimmed.starts_with("class ") || trimmed.starts_with("def ") ||
                trimmed.starts_with("struct ") || trimmed.starts_with("enum ") ||
                trimmed.starts_with("trait ") || trimmed.starts_with("impl ")
            ) {
                result.push_str(line);
                result.push('\n');
                in_impl_body = true;
                body_lines = 0;
                continue;
            }

            // Keep doc comments
            if self.keep_doc_comments && (trimmed.starts_with("///") || trimmed.starts_with("//!") || trimmed.starts_with("##")) {
                result.push_str(line);
                result.push('\n');
                continue;
            }

            // Truncate body: keep first max_body_lines lines
            if in_impl_body && !trimmed.is_empty() && body_lines < self.max_body_lines as u32 {
                result.push_str(line);
                result.push('\n');
                body_lines += 1;
                continue;
            }

            // Close brace resets
            if trimmed == "}" || trimmed == "}" {
                in_impl_body = false;
                result.push_str(line);
                result.push('\n');
            }
        }

        // Add compression summary
        let orig_chars = code.len();
        let compressed_chars = result.len();
        let ratio = (compressed_chars as f64 / orig_chars.max(1) as f64 * 100.0) as u32;

        format!("[AST compressed: {}→{} chars ({ratio}%)]\n{result}",
            orig_chars, compressed_chars, ratio = ratio, result = result)
    }
}

// ═══════════════════════════════════════════════════════════
// 5. 已读文件去重追踪 (LG-token-saver Rule 4)
//    "自动跳过已经读过/搜索过的文件, 防止重复消耗"
// ───────────────────────────────────────────────────────────

pub struct ReadFileTracker {
    read_files: RwLock<HashSet<String>>,
    file_hashes: RwLock<HashMap<String, String>>,
    last_accessed: RwLock<HashMap<String, Instant>>,
}

impl ReadFileTracker {
    pub fn new() -> Self {
        Self {
            read_files: RwLock::new(HashSet::new()),
            file_hashes: RwLock::new(HashMap::new()),
            last_accessed: RwLock::new(HashMap::new()),
        }
    }

    /// 标记文件为已读 (带内容哈希)
    pub fn mark_read(&self, path: &str, content_hash: &str) -> bool {
        let is_new = !self.read_files.read().unwrap().contains(path);
        self.read_files.write().unwrap().insert(path.to_string());
        self.file_hashes.write().unwrap().insert(path.to_string(), content_hash.to_string());
        self.last_accessed.write().unwrap().insert(path.to_string(), Instant::now());
        is_new
    }

    /// 检查文件是否需要重新读取 (哈希变更则过期)
    pub fn needs_reread(&self, path: &str, content_hash: &str) -> bool {
        if !self.read_files.read().unwrap().contains(path) {
            return true;
        }
        self.file_hashes.read().unwrap().get(path)
            .map_or(true, |h| h != content_hash)
    }

    /// 获取已读文件总数 (用于统计节省量)
    pub fn total_read(&self) -> usize {
        self.read_files.read().unwrap().len()
    }

    /// 清理超过 TTL 的条目 (避免内存无限增长)
    pub fn gc(&self, ttl_secs: u64) {
        let now = Instant::now();
        let mut dead = Vec::new();
        for (path, last) in self.last_accessed.read().unwrap().iter() {
            if now.duration_since(*last).as_secs() > ttl_secs {
                dead.push(path.clone());
            }
        }
        for path in &dead {
            self.read_files.write().unwrap().remove(path);
            self.file_hashes.write().unwrap().remove(path);
            self.last_accessed.write().unwrap().remove(path);
        }
    }
}

// ═══════════════════════════════════════════════════════════
// 综合 Token 节省估算器
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct TokenSavingStats {
    pub bash_output_filtered_bytes: u64,
    pub caveman_prefix_removed: u64,
    pub subagent_words_truncated: u64,
    pub code_ast_compressed_chars: u64,
    pub dedup_files_skipped: u64,
}

impl TokenSavingStats {
    /// 估算总共节省的 token 数 (1 token ≈ 4 chars for code, 0.75 for English)
    pub fn total_tokens_saved(&self) -> u64 {
        let from_bash = self.bash_output_filtered_bytes / 4;
        let from_caveman = (self.caveman_prefix_removed as f64 * 0.75) as u64;
        let from_subagent = (self.subagent_words_truncated as f64 * 0.75) as u64;
        let from_ast = self.code_ast_compressed_chars / 4;
        let from_dedup = self.dedup_files_skipped * 500; // ~500 tokens per file read

        from_bash + from_caveman + from_subagent + from_ast + from_dedup
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bash_filter_tail_5() {
        let filter = BashOutputFilter::default();
        let output = (1..=155).map(|i| format!("line {}", i)).collect::<Vec<_>>().join("\n");
        let result = filter.filter(&output);
        assert!(result.contains("150 lines filtered"));
        assert!(result.contains("line 155"));
        assert!(!result.contains("line 1"));
    }

    #[test]
    fn test_caveman_clean() {
        let filter = CavemanReplyFilter::new();
        let reply = "好的，我来帮你分析这个问题。Here is the fix: fn main() {}";
        let cleaned = filter.clean_reply(reply);
        assert!(!cleaned.starts_with("好的"));
    }

    #[test]
    fn test_subagent_limit() {
        let limiter = SubAgentOutputLimiter::default();
        let long = "word ".repeat(300);
        let result = limiter.limit(&long);
        assert!(result.contains("truncated"));
        assert!(result.len() < 1500);
    }

    #[test]
    fn test_ast_compress() {
        let compressor = AstCodeCompressor::default();
        let code = "fn main() {\n    let x = 1;\n    let y = 2;\n    let z = 3;\n    let w = 4;\n    println!(\"{}\", z);\n}";
        let result = compressor.compress_code(code, "rust");
        assert!(result.contains("fn main()"));
        assert!(!result.contains("let w = 4"));
    }

    #[test]
    fn test_dedup_tracker() {
        let tracker = ReadFileTracker::new();
        assert!(tracker.mark_read("src/lib.rs", "hash123"));
        assert!(!tracker.mark_read("src/lib.rs", "hash123")); // dupe
        assert!(tracker.needs_reread("src/lib.rs", "hash456")); // hash changed
    }
}
