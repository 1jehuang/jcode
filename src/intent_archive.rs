//! 用户意图独立存档 — 对标 Claude Code 的 conversationSummary/user_preferences
//!
//! 核心原则：
//!   1. 用户原始意图单独存档（不与 AI 中间结论混在一起被压缩）
//!   2. 存档用结构化 schema，压缩后仍可恢复关键信息
//!   3. 引用 Claude Code 的 "Key Decisions + Current Goal" 分类模式

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// 用户意图存档（对标 Claude Code conversationSummary.json）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntentArchive {
    /// 会话唯一标识
    pub session_id: String,
    /// 用户原始诉求（逐条保存，不做摘要）
    pub user_requests: Vec<TimestampedIntent>,
    /// AI 关键决策（独立保存，与用户意图分开）
    pub key_decisions: Vec<KeyDecision>,
    /// 当前目标（对标 Claude Code "Current Goal"）
    pub current_goal: Option<String>,
    /// 用户偏好（对标 Claude Code "User Preferences"）
    pub user_preferences: HashMap<String, String>,
    /// 最后更新时间戳
    pub last_updated: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimestampedIntent {
    /// Unix 时间戳
    pub timestamp: u64,
    /// 原始原文（完整保留，不压缩不摘要）
    pub raw_text: String,
    /// 语言标记（zh/en/...）
    pub language: String,
    /// 意图分类（question / task / bug_report / design / general）
    pub category: IntentCategory,
    /// 关键实体的快速索引
    pub entities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum IntentCategory {
    Question,
    Task,
    BugReport,
    Design,
    General,
}

impl IntentCategory {
    pub fn classify(text: &str) -> Self {
        let lower = text.to_lowercase();
        if lower.contains("?") || lower.contains("?") || lower.contains("how") || lower.contains("怎么") || lower.contains("什么") {
            Self::Question
        } else if lower.contains("bug") || lower.contains("fix") || lower.contains("修") || lower.contains("错误") {
            Self::BugReport
        } else if lower.contains("design") || lower.contains("设计") || lower.contains("架构") || lower.contains("prototype") {
            Self::Design
        } else if lower.contains("do") || lower.contains("做") || lower.contains("写") || lower.contains("create") || lower.contains("build") {
            Self::Task
        } else {
            Self::General
        }
    }
}

/// AI 关键决策（与用户意图分离保存）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyDecision {
    pub timestamp: u64,
    pub decision: String,
    pub context: String,
    pub related_user_request_index: Option<usize>,
}

impl IntentArchive {
    /// 创建新存档
    pub fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            user_requests: Vec::new(),
            key_decisions: Vec::new(),
            current_goal: None,
            user_preferences: HashMap::new(),
            last_updated: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }

    /// 保存用户请求（原始原文，不修改）
    pub fn save_user_intent(&mut self, text: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let lang = crate::intent_archive::zh_tokenizer::detect_zh_ratio(text);

        let entities = self.extract_entities(text);

        self.user_requests.push(TimestampedIntent {
            timestamp: now,
            raw_text: text.to_string(),
            language: if lang > 0.3 { "zh" } else { "en" }.into(),
            category: IntentCategory::classify(text),
            entities,
        });
        self.last_updated = now;
    }

    /// 保存 AI 关键决策（独立于用户意图）
    pub fn save_decision(&mut self, decision: &str, context: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        self.key_decisions.push(KeyDecision {
            timestamp: now,
            decision: decision.to_string(),
            context: context.to_string(),
            related_user_request_index: self.user_requests.len().checked_sub(1),
        });
        self.last_updated = now;
    }

    /// 设置当前目标
    pub fn set_current_goal(&mut self, goal: &str) {
        self.current_goal = Some(goal.to_string());
    }

    /// 设置用户偏好
    pub fn set_preference(&mut self, key: &str, value: &str) {
        self.user_preferences.insert(key.to_string(), value.to_string());
    }

    /// 生成压缩时可注入的上下文摘要（只读，不动原存档）
    pub fn build_compaction_context(&self) -> String {
        let mut ctx = String::new();

        // 当前目标（对标 Claude Code "Current Goal"）
        if let Some(ref goal) = self.current_goal {
            ctx.push_str(&format!("## Current Goal\n{}\n\n", goal));
        }

        // 用户原始请求（保留最近 3 条原文）
        if !self.user_requests.is_empty() {
            ctx.push_str("## Original User Requests\n");
            for (i, req) in self.user_requests.iter().rev().take(3).enumerate() {
                let category = match req.category {
                    IntentCategory::Question => "❓",
                    IntentCategory::Task => "📋",
                    IntentCategory::BugReport => "🐛",
                    IntentCategory::Design => "🎨",
                    IntentCategory::General => "💬",
                };
                ctx.push_str(&format!(
                    "{} [{}] [{}] {}\n",
                    i + 1,
                    req.language,
                    category,
                    req.raw_text
                ));
            }
            ctx.push('\n');
        }

        // 用户偏好
        if !self.user_preferences.is_empty() {
            ctx.push_str("## User Preferences\n");
            for (k, v) in &self.user_preferences {
                ctx.push_str(&format!("- {}: {}\n", k, v));
            }
            ctx.push('\n');
        }

        // 关键决策
        if !self.key_decisions.is_empty() {
            ctx.push_str("## Key Decisions\n");
            for d in self.key_decisions.iter().rev().take(5) {
                ctx.push_str(&format!("- {}\n", d.decision));
            }
            ctx.push('\n');
        }

        ctx
    }

    /// 简单实体提取（代码符号、文件路径、URL）
    fn extract_entities(&self, text: &str) -> Vec<String> {
        let mut entities = Vec::new();
        // 匹配文件路径
        let file_re = regex_lite::Regex::new(r"[a-zA-Z0-9_/.-]+\.(rs|py|ts|js|go|java|yaml|toml|json|md)");
        let url_re = regex_lite::Regex::new(r"https?://[^\s]+");
        let symbol_re = regex_lite::Regex::new(r"`([a-zA-Z_][a-zA-Z0-9_:]*)`");

        if let Ok(re) = &file_re {
            for m in re.find_iter(text) {
                entities.push(m.as_str().to_string());
            }
        }
        if let Ok(re) = &url_re {
            for m in re.find_iter(text).take(3) {
                entities.push(m.as_str().to_string());
            }
        }
        if let Ok(re) = &symbol_re {
            for m in re.find_iter(text).take(5) {
                entities.push(format!("symbol:{}", &m.as_str()[1..m.as_str().len() - 1]));
            }
        }

        entities.truncate(20); // 最多20个实体
        entities
    }

    /// 序列化到文件
    pub async fn save_to_disk(&self, base_dir: &PathBuf) -> Result<(), std::io::Error> {
        std::fs::create_dir_all(base_dir)?;
        let path = base_dir.join(format!("intent_archive_{}.json", self.session_id));
        let json = serde_json::to_string_pretty(self)?;
        tokio::fs::write(&path, json).await
    }

    /// 从文件加载
    pub async fn load_from_disk(base_dir: &PathBuf, session_id: &str) -> Result<Self, std::io::Error> {
        let path = base_dir.join(format!("intent_archive_{}.json", session_id));
        let json = tokio::fs::read_to_string(&path).await?;
        Ok(serde_json::from_str(&json)?)
    }
}

/// 中文/Unicode 感知的分词器 — char bigram + is_zh 检测
pub mod zh_tokenizer {
    /// 检测文本中中文字符比例
    pub fn detect_zh_ratio(text: &str) -> f64 {
        let total = text.chars().count() as f64;
        if total == 0.0 {
            return 0.0;
        }
        let zh = text.chars().filter(|c| is_zh_char(*c)).count() as f64;
        zh / total
    }

    /// 中文字符检测（CJK 统一表意文字区域）
    pub fn is_zh_char(c: char) -> bool {
        matches!(c,
            '\u{4E00}'..='\u{9FFF}'   // CJK Unified Ideographs
            | '\u{3400}'..='\u{4DBF}'  // CJK Extension A
            | '\u{F900}'..='\u{FAFF}'  // CJK Compatibility Ideographs
            | '\u{3000}'..='\u{303F}'  // CJK Symbols and Punctuation
            | '\u{FF00}'..='\u{FFEF}'  // Halfwidth and Fullwidth Forms
        )
    }

    /// char bigram 分词（中文/Unicode 通用，一行可写完）
    /// 对标 Claude Code 的 Unicode-aware truncation
    pub fn char_bigrams(text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        chars.windows(2)
            .map(|w| w.iter().collect::<String>())
            .collect()
    }

    /// 通用分词：中文用 char bigram，英文用空格分词
    pub fn tokenize(text: &str) -> Vec<String> {
        if detect_zh_ratio(text) > 0.3 {
            // 中文路径：char bigram
            let mut tokens = char_bigrams(text);
            // 同时保留单词级token（英文混排场景）
            for word in text.split_whitespace() {
                if word.chars().any(is_zh_char) {
                    tokens.push(word.to_string());
                }
            }
            tokens
        } else {
            // 英文路径：空格分词
            text.split_whitespace().map(|s| s.to_string()).collect()
        }
    }

    /// 中文友好的 token 估算（替代错误的 CHARS_PER_TOKEN=4）
    pub fn estimate_tokens(text: &str) -> usize {
        let chars = text.chars().count();
        let zh_ratio = detect_zh_ratio(text);

        // 中文 ~1.5 tokens/char，英文 ~0.25 tokens/char
        let zh_estimate = (chars as f64 * zh_ratio * 1.5) as usize;
        let en_estimate = (chars as f64 * (1.0 - zh_ratio) * 0.25) as usize;

        zh_estimate + en_estimate
    }

    /// 在 UTF-8 字符边界处安全截断（对标 Claude Code 's utf8CharBoundary）
    pub fn truncate_at_char_boundary(text: &str, max_chars: usize) -> &str {
        if text.len() <= max_chars {
            return text;
        }
        let mut end = max_chars;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_is_zh_char() {
            assert!(is_zh_char('你'));
            assert!(is_zh_char('好'));
            assert!(!is_zh_char('a'));
            assert!(!is_zh_char('1'));
        }

        #[test]
        fn test_detect_zh_ratio() {
            assert!(detect_zh_ratio("你好世界") > 0.9);
            assert!(detect_zh_ratio("hello world") < 0.1);
            let mixed = "帮我把 bug 修复一下 please";
            assert!(detect_zh_ratio(mixed) > 0.3);
        }

        #[test]
        fn test_char_bigrams() {
            let tokens = char_bigrams("你好");
            assert_eq!(tokens, vec!["你好".to_string()]);

            let tokens_multi = char_bigrams("你好世界");
            assert_eq!(tokens_multi.len(), 3);
        }

        #[test]
        fn test_tokenize() {
            let zh_tokens = tokenize("你好世界");
            assert!(!zh_tokens.is_empty());

            let en_tokens = tokenize("hello world");
            assert_eq!(en_tokens, vec!["hello", "world"]);
        }

        #[test]
        fn test_estimate_tokens() {
            let en = estimate_tokens("hello world");
            assert!(en > 0 && en <= 10); // ~2-3 tokens

            let zh = estimate_tokens("你好世界，这是一个测试");
            assert!(zh > en); // 中文应该更多
        }

        #[test]
        fn test_truncate_at_char_boundary() {
            let text = "hello 你好 world";
            let truncated = truncate_at_char_boundary(text, 10);
            assert!(truncated.len() <= 10);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_intent_archive_basic() {
        let mut archive = IntentArchive::new("test-session");

        archive.save_user_intent("帮我修复 Cargo.toml 里面的 bug");
        archive.save_user_intent("能否设计一个新的 API 接口？");

        assert_eq!(archive.user_requests.len(), 2);
        assert_eq!(archive.user_requests[0].language, "zh");
        assert_eq!(archive.user_requests[1].category, IntentCategory::Design);
    }

    #[test]
    fn test_intent_archive_preserves_original_text() {
        let mut archive = IntentArchive::new("test");
        let original = "请确保 `src/main.rs` 的 `fn main()` 函数不会被删除";

        archive.save_user_intent(original);
        assert_eq!(archive.user_requests[0].raw_text, original);
    }

    #[test]
    fn test_build_compaction_context() {
        let mut archive = IntentArchive::new("test");
        archive.set_current_goal("重构 delivery_pipeline.rs");
        archive.save_user_intent("编译错误太多，帮我修");
        archive.set_preference("language", "Rust");
        archive.save_decision("使用 6 级柔性匹配", "对标 Claude Code FileEditTool");

        let ctx = archive.build_compaction_context();
        assert!(ctx.contains("Current Goal"));
        assert!(ctx.contains("Original User Requests"));
        assert!(ctx.contains("User Preferences"));
        assert!(ctx.contains("Key Decisions"));
    }

    #[test]
    fn test_intent_category_classification() {
        assert_eq!(IntentCategory::classify("怎么修这个 bug？"), IntentCategory::Question);
        assert_eq!(IntentCategory::classify("fix the memory leak"), IntentCategory::BugReport);
        assert_eq!(IntentCategory::classify("设计一个 REST API"), IntentCategory::Design);
        assert_eq!(IntentCategory::classify("写一个单元测试"), IntentCategory::Task);
    }

    #[tokio::test]
    async fn test_save_load_roundtrip() -> Result<(), std::io::Error> {
        let mut archive = IntentArchive::new("roundtrip-test");
        archive.save_user_intent("测试存档");
        archive.set_current_goal("验证序列化");

        let dir = tempfile::tempdir().unwrap();
        archive.save_to_disk(&dir.path().to_path_buf()).await?;

        let loaded = IntentArchive::load_from_disk(&dir.path().to_path_buf(), "roundtrip-test").await?;
        assert_eq!(loaded.user_requests.len(), 1);
        assert_eq!(loaded.user_requests[0].raw_text, "测试存档");
        Ok(())
    }
}
