//! SKILL.md 兼容层 — 对标 mattpocock/skills (74K⭐) Agent Skills 开放标准
//!
//! 加载 `.SKILL.md` 文件，解析 YAML frontmatter + Markdown body。
//! CarpAI 的 21 个技能模板均使用此格式。
//!
//! 目录结构:
//!   .carpai/skills/<skill-name>/SKILL.md
//!
//! 关键改进 (v2):
//!   - YAML frontmatter 解析 (name, description, allowed-tools, category)
//!   - 父目录名作为 skill name fallback
//!   - 21 个 mattpocock-style skill 模板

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
    pub triggers: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub category: String,
    pub instructions: String,
    pub examples: Vec<String>,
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
    /// 加载所有 SKILL.md 文件（递归扫描子目录）
    pub async fn load_all(&self) -> Vec<SkillMd> {
        let mut skills = Vec::new();
        let Ok(mut dir) = tokio::fs::read_dir(&self.skills_dir).await else { return skills; };

        while let Ok(Some(entry)) = dir.next_entry().await {
            let path = entry.path();

            // 支持两种目录结构:
            //   .carpai/skills/<name>/SKILL.md   (子目录模式 — 推荐)
            //   .carpai/skills/<name>.SKILL.md   (扁平模式 — 兼容旧版)
            if path.is_dir() {
                let skill_md = path.join("SKILL.md");
                if skill_md.exists() {
                    if let Some(skill) = self.parse(&skill_md).await {
                        skills.push(skill);
                    }
                }
            } else if path.extension().map_or(true, |e| e != "md") {
                continue;
            } else if path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .contains("SKILL")
            {
                if let Some(skill) = self.parse(&path).await {
                    skills.push(skill);
                }
            }
        }

        let names: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
        self.loaded.write().unwrap().extend(
            names.iter().cloned().zip(skills.iter().cloned())
        );
        let with_desc = skills.iter().filter(|s| !s.description.is_empty()).count();
        info!(
            "SKILL.md loader: {} skill(s) from {} ({} with descriptions)",
            skills.len(),
            self.skills_dir.display(),
            with_desc,
        );
        skills
    }

    /// 解析 SKILL.md — 支持 YAML frontmatter + Markdown body
    async fn parse(&self, path: &std::path::Path) -> Option<SkillMd> {
        let content = tokio::fs::read_to_string(path).await.ok()?;

        // 从父目录名提取 skill name (.carpai/skills/grill-me/SKILL.md → "grill-me")
        let name = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| {
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .replace(".SKILL", "")
            });

        let mut description = String::new();
        let mut allowed_tools = Vec::new();
        let mut category = String::new();
        let body_start: usize;

        // ── 尝试解析 YAML frontmatter (--- 包裹) ──
        if content.trim_start().starts_with("---") {
            let rest = content.trim_start().strip_prefix("---")?;
            if let Some(end_idx) = rest.find("\n---") {
                let frontmatter = &rest[..end_idx];
                body_start = content.find("\n---").map(|i| i + 4).unwrap_or(0);

                for line in frontmatter.lines() {
                    let trimmed = line.trim();
                    if let Some((key, value)) = trimmed.split_once(':') {
                        let key = key.trim();
                        let value = value.trim();
                        match key {
                            "name" => { /* name already set from dir */ }
                            "description" => description = value.to_string(),
                            "allowed-tools" | "allowed_tools" => {
                                allowed_tools = value
                                    .trim_matches(|c| c == '[' || c == ']')
                                    .split(',')
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                            }
                            "category" => category = value.to_string(),
                            "version" | "tags" | "dependencies" => {
                                // 预留字段，暂不处理
                            }
                            _ => {}
                        }
                    }
                }
            } else {
                body_start = 0;
            }
        } else {
            // 无 frontmatter — 整个文件是指令
            body_start = 0;
        }

        // ── Body: 从第一个 `# ` 标题开始 ──
        let body = &content[body_start..];
        let body_clean = body.trim_start().trim_start_matches("---").trim();

        // 如果没有 frontmatter description，从 Markdown 中提取
        if description.is_empty() {
            description = body_clean
                .lines()
                .find(|l| l.starts_with(">"))
                .map(|l| l.trim_start_matches("> ").to_string())
                .unwrap_or_else(|| {
                    body_clean
                        .lines()
                        .find(|l| l.starts_with("description:"))
                        .map(|l| l.trim_start_matches("description:").trim().to_string())
                        .unwrap_or_default()
                });
        }

        let instructions = body_clean.to_string();

        // 提取代码块作为示例
        let examples: Vec<String> = body_clean
            .lines()
            .collect::<Vec<_>>()
            .windows(2)
            .filter_map(|w| {
                if w[0].trim().starts_with("```") && !w[1].trim().starts_with("```") {
                    let mut block = String::new();
                    block.push_str(w[0]);
                    block.push('\n');
                    // 找到对应的结束 ```
                    Some(block)
                } else {
                    None
                }
            })
            .collect();

        Some(SkillMd {
            name,
            description,
            triggers: Vec::new(),
            allowed_tools,
            category,
            instructions,
            examples,
        })
    }

    /// 按名称获取 skill
    pub fn get(&self, name: &str) -> Option<SkillMd> {
        self.loaded.read().unwrap().get(name).cloned()
    }

    // ── /grill-me: 需求对齐强制审查 (mattpocock 核心 Skill) ──

    pub async fn grill_me(&self, requirement: &str, implementation: &str) -> Vec<String> {
        let mut gaps = Vec::new();
        let checks = [
            ("tests", "Does the implementation include tests?"),
            ("error_handling", "Are errors handled gracefully?"),
            ("types", "Are Rust types properly defined?"),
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
        for word in requirement.split_whitespace() {
            if word.len() > 4 && !implementation.contains(word) {
                gaps.push(format!("⚠ REQUIREMENT '{}' not reflected in implementation", word));
            }
        }
        gaps
    }

    // ── /diagnose: 结构化调试 ──

    pub async fn diagnose(&self, error_message: &str, context_file: &str) -> Vec<String> {
        let mut diagnosis = Vec::new();
        let msg = error_message.to_lowercase();
        diagnosis.push(format!("🔍 Diagnosing: {} (context: {})",
            &error_message[..std::cmp::min(80, error_message.len())], context_file));
        if msg.contains("cannot find") || msg.contains("not found") {
            diagnosis.push("📌 ROOT: Missing import or unresolved reference".into());
        }
        if msg.contains("mismatched types") {
            diagnosis.push("📌 ROOT: Type mismatch — check function signatures".into());
        }
        if msg.contains("borrow") || msg.contains("move") {
            diagnosis.push("📌 ROOT: Ownership/Borrowing — try .clone() or &.as_ref()".into());
        }
        if msg.contains("unwrap") || msg.contains("panic") {
            diagnosis.push("📌 ROOT: Unwrapping on None/Err — use proper error handling".into());
        }
        if msg.contains("trait") || msg.contains("not implemented") {
            diagnosis.push("📌 ROOT: Missing trait implementation".into());
        }
        if diagnosis.len() == 1 {
            diagnosis.push("ℹ No pattern matched — manual investigation needed".into());
        }
        diagnosis
    }

    // ── /improve-codebase: 架构改进 ──

    pub async fn improve_codebase(&self, _workspace: &str) -> Vec<String> {
        let mut suggestions = Vec::new();
        let dir = self.skills_dir.parent()
            .unwrap_or(&self.skills_dir)
            .parent()
            .unwrap_or(&self.skills_dir);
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
    async fn test_parse_frontmatter() {
        let loader = SkillMdLoader::default();
        let tmp = std::env::temp_dir().join("test_skill");
        let _ = std::fs::create_dir_all(&tmp);
        let path = tmp.join("SKILL.md");
        let content = "---\nname: test-skill\ndescription: A test skill\nallowed-tools: bash, read\n---\n\n# Test\n\n> Quick test\n\n```rust\nfn main() {}\n```\n";
        std::fs::write(&path, content).unwrap();

        let skill = loader.parse(&path).await.unwrap();
        assert_eq!(skill.name, "test_skill"); // dir name
        assert_eq!(skill.description, "A test skill");
        assert_eq!(skill.allowed_tools, vec!["bash", "read"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
