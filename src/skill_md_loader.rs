//! SKILL.md 兼容层 — 对标 mattpocock/skills (74K⭐) Agent Skills 开放标准
//!
//! 加载 `.SKILL.md` 文件，使 CarpAI 兼容任何遵循 Agent Skills 标准的工具生态。
//!
//! 格式:
//!   .carpai/skills/<name>.SKILL.md
//!
//! 关键改进:
//!   - /grill-me: 需求对齐强制审查
//!   - /diagnose: 结构化调试分析
//!   - /improve-codebase: 架构级改进

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use tracing::info;

static LOADER: OnceLock<SkillMdLoader> = OnceLock::new();

pub fn global() -> &'static SkillMdLoader {
    LOADER.get_or_init(SkillMdLoader::default)
}

pub fn init() { global(); }

/// 从 Markdown 加载的 Skill 定义
#[derive(Debug, Clone)]
pub struct SkillMd {
    pub name: String,
    pub description: String,
    pub triggers: Vec<String>,    // 触发词
    pub instructions: String,     // 核心指令
    pub examples: Vec<String>,    // 使用示例
}

#[derive(Debug)]
pub struct SkillMdLoader {
    pub skills_dir: PathBuf,
    pub loaded: std::sync::RwLock<HashMap<String, SkillMd>>,
}

impl Default for SkillMdLoader {
    fn default() -> Self {
        let dir = std::env::current_dir().unwrap_or_default()
            .join(".carpai").join("skills");
        let _ = std::fs::create_dir_all(&dir);
        Self { skills_dir: dir, loaded: Default::default() }
    }
}

impl SkillMdLoader {
    /// 加载所有 .SKILL.md 文件
    pub async fn load_all(&self) -> Vec<SkillMd> {
        let mut skills = Vec::new();
        let Ok(mut dir) = tokio::fs::read_dir(&self.skills_dir).await else { return skills; };
        while let Ok(Some(entry)) = dir.next_entry().await {
            let path = entry.path();
            if path.extension().map_or(true, |e| e != "md") { continue; }
            if !path.file_name().unwrap_or_default().to_string_lossy().contains("SKILL") { continue; }
            if let Some(skill) = self.parse(&path).await {
                skills.push(skill);
            }
        }
        let names: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
        self.loaded.write().unwrap().extend(names.iter().cloned().zip(skills.iter().cloned()));
        info!("SKILL.md loader: {} skill(s) from {}", skills.len(), self.skills_dir.display());
        skills
    }

    /// 解析单个 SKILL.md 文件
    async fn parse(&self, path: &PathBuf) -> Option<SkillMd> {
        let content = tokio::fs::read_to_string(path).await.ok()?;
        let name = path.file_stem()?.to_string_lossy()
            .replace(".SKILL", "").replace("-", "_");

        // 解析 frontmatter 风格的元数据
        let desc = content.lines().find(|l| l.starts_with(">")).unwrap_or("")
            .trim_start_matches("> ").to_string();

        let triggers: Vec<String> = content.lines()
            .filter(|l| l.starts_with("Triggers:"))
            .flat_map(|l| l.trim_start_matches("Triggers:").split(','))
            .map(|s| s.trim().to_string())
            .collect();

        let instructions = content.clone();
        let examples: Vec<String> = content.lines()
            .filter(|l| l.starts_with("```"))
            .collect::<Vec<_>>()
            .chunks(2)
            .map(|c| c.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n"))
            .collect();

        Some(SkillMd { name, description: desc, triggers, instructions, examples })
    }

    // ── /grill-me: 需求对齐强制审查 (mattpocock 核心 Skill) ──

    /// 强制需求对齐 — 检查实现是否违背原始需求
    pub async fn grill_me(&self, requirement: &str, implementation: &str) -> Vec<String> {
        let mut gaps = Vec::new();

        // 必备检查项
        let checks = [
            ("tests", "Does the implementation include tests?"),
            ("error_handling", "Are errors handled gracefully?"),
            ("types", "Are TypeScript/Rust types properly defined?"),
            ("edge_cases", "Are edge cases (empty/null/max) considered?"),
            ("docs", "Is there documentation for the new feature?"),
            ("performance", "Were performance implications considered?"),
            ("security", "Were security implications reviewed?"),
        ];

        for (tag, question) in &checks {
            if !implementation.to_lowercase().contains(&tag.to_lowercase()) {
                gaps.push(format!("⚠ MISSING [{}]: {}", tag, question));
            }
        }

        // 检查需求关键字的覆盖
        for word in requirement.split_whitespace() {
            if word.len() > 4 && !implementation.contains(word) {
                gaps.push(format!("⚠ REQUIREMENT '{}' not reflected in implementation", word));
            }
        }

        gaps
    }

    // ── /diagnose: 结构化调试 (mattpocock 核心 Skill) ──

    /// 结构化错误诊断
    pub async fn diagnose(&self, error_message: &str, context_file: &str) -> Vec<String> {
        let mut diagnosis = Vec::new();
        let msg = error_message.to_lowercase();

        diagnosis.push(format!("🔍 Diagnosing: {} (context: {})",
            &error_message[..std::cmp::min(80, error_message.len())], context_file));

        if msg.contains("cannot find") || msg.contains("not found") {
            diagnosis.push("📌 ROOT: Missing import or unresolved reference".into());
            diagnosis.push("→ Check: module path, feature gates, Cargo.toml deps".into());
        }
        if msg.contains("mismatched types") {
            diagnosis.push("📌 ROOT: Type mismatch".into());
            diagnosis.push("→ Check: function signature vs call site argument types".into());
        }
        if msg.contains("borrow") || msg.contains("move") {
            diagnosis.push("📌 ROOT: Ownership/Borrowing issue".into());
            diagnosis.push("→ Check: .clone(), &.as_ref(), move closures".into());
        }
        if msg.contains("unwrap") || msg.contains("panic") {
            diagnosis.push("📌 ROOT: Unwrapping on None/Err".into());
            diagnosis.push("→ Replace with .ok_or_else() or proper error propagation".into());
        }
        if msg.contains("trait") || msg.contains("not implemented") {
            diagnosis.push("📌 ROOT: Missing trait implementation".into());
            diagnosis.push("→ Check: #[async_trait] annotation, impl bounds".into());
        }

        if diagnosis.len() == 1 {
            diagnosis.push("ℹ No pattern matched — manual investigation needed".into());
        }
        diagnosis
    }

    // ── /improve-codebase: 架构改进 ──

    /// 架构级改进建议
    pub async fn improve_codebase(&self, _workspace: &str) -> Vec<String> {
        let mut suggestions = Vec::new();
        let dir = self.skills_dir.parent().unwrap_or(&self.skills_dir).parent().unwrap_or(&self.skills_dir);

        // 检查单文件大小
        if let Ok(entries) = std::fs::read_dir(dir.join("src")) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().map_or(true, |e| e != "rs") { continue; }
                if let Ok(meta) = std::fs::metadata(&path) {
                    if meta.len() > 50_000 {
                        suggestions.push(format!("📊 Large file: {} ({:.0}KB) — consider splitting",
                            path.file_name().unwrap_or_default().to_string_lossy(),
                            meta.len() as f64 / 1024.0));
                    }
                }
            }
        }

        // 检查 mod.rs 声明数量
        let lib = dir.join("src").join("lib.rs");
        if let Ok(content) = std::fs::read_to_string(&lib) {
            let mod_count = content.lines().filter(|l| l.trim().starts_with("pub mod")).count();
            if mod_count > 50 {
                suggestions.push(format!("📊 {} pub mod declarations in lib.rs — consider sub-modules", mod_count));
            }
        }

        if suggestions.is_empty() {
            suggestions.push("✅ Codebase architecture looks reasonable".into());
        }
        suggestions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_global() {
        let loader = global();
        assert!(loader.skills_dir.ends_with("skills"));
    }

    #[tokio::test]
    async fn test_grill_me() {
        let loader = SkillMdLoader::default();
        let gaps = loader.grill_me("login with tests and docs", "fn login() { /* impl */ }").await;
        assert!(gaps.iter().any(|g| g.contains("tests")));
        assert!(gaps.iter().any(|g| g.contains("docs")));
    }

    #[tokio::test]
    async fn test_diagnose_borrow() {
        let loader = SkillMdLoader::default();
        let result = loader.diagnose("cannot borrow `x` as mutable", "src/main.rs").await;
        assert!(result.iter().any(|r| r.contains("Ownership")));
    }

    #[tokio::test]
    async fn test_diagnose_type_mismatch() {
        let loader = SkillMdLoader::default();
        let result = loader.diagnose("mismatched types: expected String, found &str", "src/lib.rs").await;
        assert!(result.iter().any(|r| r.contains("Type mismatch")));
    }
}
