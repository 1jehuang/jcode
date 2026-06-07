//! # SKILL.md 自动生成器
//!
//! 基于 CLI-Anything 的 Phase 6.5 理念：从工具元数据自动生成 SKILL.md，
//! 供 AI Agent 发现和编排工具能力。
//!
//! ## 输入源
//! - MCP 工具元数据 (`McpTool { name, description, input_schema }`)
//! - Crate 元数据 (Cargo.toml name/description)
//! - 自定义工具描述
//!
//! ## 输出格式
//! YAML frontmatter + Markdown 指令正文，遵循 CarpAI SKILL.md 规范。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

// ============ 输入类型 ============

/// MCP 工具元数据（来自 carpai-mcp-advanced）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolMetadata {
    /// 工具名称（如 "bash", "read", "write"）
    pub name: String,
    /// 工具描述
    pub description: Option<String>,
    /// JSON Schema 参数定义
    pub input_schema: serde_json::Value,
    /// 工具来源（MCP server 名称）
    pub source: Option<String>,
}

/// Crate 元数据（来自 Cargo.toml）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrateMetadata {
    /// Crate 名称
    pub name: String,
    /// 版本
    pub version: Option<String>,
    /// 描述
    pub description: Option<String>,
    /// 作者
    pub authors: Option<Vec<String>>,
    /// 关键词
    pub keywords: Option<Vec<String>>,
}

// ============ SKILL.md 模型 ============

/// SKILL.md 的 YAML frontmatter
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillFrontmatter {
    /// 技能名称（唯一标识）
    pub name: String,
    /// 技能描述（Agent 用于搜索匹配）
    pub description: String,
    /// 允许使用的工具列表
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    /// 技能版本
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// 技能分类
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// 标签
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// 依赖的其他技能
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

/// 完整的 SKILL.md 文件
#[derive(Debug, Clone)]
pub struct SkillMd {
    /// YAML 前置元数据
    pub frontmatter: SkillFrontmatter,
    /// Markdown 正文（技能指令）
    pub body: String,
}

// ============ 生成器 ============

/// SKILL.md 生成器配置
#[derive(Debug, Clone)]
pub struct SkillGenConfig {
    /// 输出目录
    pub output_dir: PathBuf,
    /// 技能分类（可选，覆盖自动检测）
    pub default_category: Option<String>,
    /// 是否在 frontmatter 中包含参数 schema
    pub include_schema: bool,
}

impl Default for SkillGenConfig {
    fn default() -> Self {
        Self {
            output_dir: PathBuf::from(".carpai/skills"),
            default_category: None,
            include_schema: false,
        }
    }
}

/// SKILL.md 自动生成器
pub struct SkillGenerator {
    config: SkillGenConfig,
}

impl SkillGenerator {
    pub fn new(config: SkillGenConfig) -> Self {
        Self { config }
    }

    /// 从 MCP 工具列表生成 SKILL.md 文件
    ///
    /// 每个工具生成一个独立的 SKILL.md，放在 `output_dir/{tool_name}/SKILL.md`
    pub fn generate_from_mcp_tools(&self, tools: &[ToolMetadata]) -> Vec<SkillMd> {
        tools
            .iter()
            .map(|tool| self.generate_single_mcp_skill(tool))
            .collect()
    }

    /// 从 Crate 列表生成 SKILL.md 文件
    ///
    /// 每个 crate 生成一个 SKILL.md
    pub fn generate_from_crates(&self, crates: &[CrateMetadata]) -> Vec<SkillMd> {
        crates
            .iter()
            .map(|crate_meta| self.generate_single_crate_skill(crate_meta))
            .collect()
    }

    /// 从 CarpAI workspace 中提取所有 crate 元数据并生成 SKILL.md
    ///
    /// 扫描 `crates/` 目录下的所有 `Cargo.toml`，
    /// 提取 name/description 并生成技能文件。
    pub fn generate_from_workspace(&self, workspace_root: &str) -> anyhow::Result<Vec<SkillMd>> {
        let crates_dir = PathBuf::from(workspace_root).join("crates");
        let mut crates = Vec::new();

        if crates_dir.exists() {
            for entry in std::fs::read_dir(&crates_dir)? {
                let entry = entry?;
                let cargo_toml = entry.path().join("Cargo.toml");
                if cargo_toml.exists() {
                    if let Some(meta) = parse_cargo_toml_light(&cargo_toml) {
                        crates.push(meta);
                    }
                }
            }
        }

        Ok(self.generate_from_crates(&crates))
    }

    /// 将 SKILL.md 批量写入磁盘
    pub fn write_all(&self, skills: &[SkillMd]) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.config.output_dir)?;

        for skill in skills {
            let skill_dir = self.config.output_dir.join(&skill.frontmatter.name);
            std::fs::create_dir_all(&skill_dir)?;
            let path = skill_dir.join("SKILL.md");
            std::fs::write(&path, &skill.render())?;
            tracing::info!(
                "Generated SKILL.md for '{}' at {}",
                skill.frontmatter.name,
                path.display()
            );
        }

        Ok(())
    }

    // ============ 内部生成逻辑 ============

    fn generate_single_mcp_skill(&self, tool: &ToolMetadata) -> SkillMd {
        let name = tool.name.clone();
        let description = tool
            .description
            .clone()
            .unwrap_or_else(|| format!("MCP tool: {}", name));

        // 从 JSON Schema 推断参数
        let params_desc = schema_to_param_list(&tool.input_schema);

        // 自动检测分类
        let category = self
            .config
            .default_category
            .clone()
            .unwrap_or_else(|| classify_tool(&name));

        // 生成正文
        let body = format!(
            r#"# {name}

{description}

## Usage

This skill wraps the MCP tool `{name}`{source}.

## Parameters

{params}

## Instructions

When asked to perform a task matching this tool's description, call
the `{name}` tool with the appropriate parameters as specified above.

## Source

- Provider: MCP Server `{source_provider}`
"#,
            name = name,
            description = description,
            source = tool
                .source
                .as_ref()
                .map(|s| format!(" from server `{}`", s))
                .unwrap_or_default(),
            params = params_desc,
            source_provider = tool.source.as_deref().unwrap_or("unknown"),
        );

        SkillMd {
            frontmatter: SkillFrontmatter {
                name: name.clone(),
                description,
                allowed_tools: vec![name.clone()],
                version: Some("1.0.0".to_string()),
                category: Some(category),
                tags: vec!["mcp".to_string(), "auto-generated".to_string()],
                dependencies: Vec::new(),
            },
            body,
        }
    }

    fn generate_single_crate_skill(&self, crate_meta: &CrateMetadata) -> SkillMd {
        let name = crate_meta.name.clone();
        let description = crate_meta
            .description
            .clone()
            .unwrap_or_else(|| format!("CarpAI crate: {}", name));

        let category = self
            .config
            .default_category
            .clone()
            .unwrap_or_else(|| classify_crate(&name));

        let version = crate_meta.version.clone().unwrap_or_else(|| "0.1.0".to_string());

        let body = format!(
            r#"# {name}

{description}

## Usage

This skill represents the `{name}` crate (v{version}) in the CarpAI workspace.

## Instructions

When asked to work with or modify the `{name}` crate:
1. Understand the crate's purpose: {description}
2. Use standard Rust development practices
3. Run `cargo check -p {name}` to verify changes

## Related

- Source: `crates/{name}/`
- Crate name for Cargo: `{name}`
"#,
            name = name,
            description = description,
            version = version,
        );

        SkillMd {
            frontmatter: SkillFrontmatter {
                name: name.clone(),
                description,
                allowed_tools: vec!["bash".to_string(), "read".to_string(), "write".to_string()],
                version: Some(version),
                category: Some(category),
                tags: crate_meta
                    .keywords
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .chain(vec!["carpai-crate".to_string(), "auto-generated".to_string()])
                    .collect(),
                dependencies: Vec::new(),
            },
            body,
        }
    }
}

// ============ 辅助函数 ============

/// 将 JSON Schema 的参数转为可读列表
fn schema_to_param_list(schema: &serde_json::Value) -> String {
    let mut result = String::new();

    if let Some(props) = schema.get("properties") {
        if let Some(props_obj) = props.as_object() {
            // 按字母排序参数
            let sorted: BTreeMap<&String, &serde_json::Value> = props_obj.iter().collect();
            for (param_name, param_schema) in sorted {
                let param_type = param_schema
                    .get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or("any");
                let param_desc = param_schema
                    .get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or("");

                let required = schema
                    .get("required")
                    .and_then(|r| r.as_array())
                    .map(|arr| arr.iter().any(|v| v.as_str() == Some(param_name)))
                    .unwrap_or(false);

                let req_mark = if required { " (required)" } else { "" };
                result.push_str(&format!(
                    "- `{}` ({}){}: {}\n",
                    param_name, param_type, req_mark, param_desc
                ));
            }
        }
    }

    if result.is_empty() {
        result.push_str("_No parameters required._\n");
    }

    result
}

/// 根据工具名推测分类
fn classify_tool(name: &str) -> String {
    let name_lower = name.to_lowercase();
    if name_lower.contains("bash") || name_lower.contains("shell") || name_lower.contains("exec") {
        "system".to_string()
    } else if name_lower.contains("read") || name_lower.contains("file") || name_lower.contains("fs")
    {
        "io".to_string()
    } else if name_lower.contains("write") || name_lower.contains("edit") {
        "edit".to_string()
    } else if name_lower.contains("grep") || name_lower.contains("search") || name_lower.contains("find")
    {
        "search".to_string()
    } else if name_lower.contains("test") || name_lower.contains("check") {
        "verification".to_string()
    } else if name_lower.contains("git") || name_lower.contains("commit") {
        "vcs".to_string()
    } else {
        "utility".to_string()
    }
}

/// 根据 crate 名称推测分类
fn classify_crate(name: &str) -> String {
    let name_lower = name.to_lowercase();
    // 使用更精确的匹配：检查 crate 名称中是否包含特征词（以 '-' 或结尾为界）
    let segments: Vec<&str> = name_lower.split('-').collect();

    if segments.contains(&"tui") || segments.contains(&"ui") {
        "ui".to_string()
    } else if segments.contains(&"agent") {
        "agent".to_string()
    } else if segments.contains(&"provider") || segments.contains(&"llm") {
        "provider".to_string()
    } else if segments.contains(&"tool") || segments.contains(&"skill") {
        "tool".to_string()
    } else if segments.contains(&"server") || segments.contains(&"api") {
        "server".to_string()
    } else if segments.contains(&"config") || segments.contains(&"setting") {
        "config".to_string()
    } else if segments.contains(&"types") || segments.contains(&"proto") {
        "types".to_string()
    } else if segments.contains(&"security") || segments.contains(&"auth") {
        "security".to_string()
    } else if segments.contains(&"test") || segments.contains(&"ci") {
        "verification".to_string()
    } else {
        "library".to_string()
    }
}

/// 轻量级 Cargo.toml 解析（只用 [package] 段中的 name/version/description/keywords/authors）
fn parse_cargo_toml_light(path: &std::path::Path) -> Option<CrateMetadata> {
    let content = std::fs::read_to_string(path).ok()?;
    let mut name = None;
    let mut version = None;
    let mut description = None;
    let mut authors = None;
    let mut keywords = None;
    let mut in_package = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[package]" {
            in_package = true;
            continue;
        }
        if trimmed.starts_with('[') && trimmed != "[package]" {
            if in_package { break; }
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some(value) = parse_toml_value(trimmed, "name") {
            name = Some(value);
        } else if let Some(value) = parse_toml_value(trimmed, "version") {
            version = Some(value);
        } else if let Some(value) = parse_toml_value(trimmed, "description") {
            description = Some(value);
        } else if let Some(value) = parse_toml_value(trimmed, "authors") {
            authors = Some(
                value
                    .trim_matches(|c| c == '[' || c == ']' || c == '"')
                    .split(',')
                    .map(|s| s.trim().trim_matches('"').to_string())
                    .collect(),
            );
        } else if let Some(value) = parse_toml_value(trimmed, "keywords") {
            keywords = Some(
                value
                    .trim_matches(|c| c == '[' || c == ']' || c == '"')
                    .split(',')
                    .map(|s| s.trim().trim_matches('"').to_string())
                    .collect(),
            );
        }
    }

    name.map(|n| CrateMetadata {
        name: n,
        version,
        description,
        authors,
        keywords,
    })
}

fn parse_toml_value(line: &str, key: &str) -> Option<String> {
    let prefix = format!("{} = ", key);
    if line.starts_with(&prefix) {
        let raw = line[prefix.len()..].trim();
        // 去除引号
        let cleaned = raw.trim_matches('"').trim_matches('\'');
        Some(cleaned.to_string())
    } else {
        None
    }
}

// ============ SkillMd 渲染 ============

impl SkillMd {
    /// 渲染为完整的 SKILL.md 文件内容
    pub fn render(&self) -> String {
        let yaml = serde_yaml::to_string(&self.frontmatter)
            .unwrap_or_else(|_| format!("name: {}\ndescription: {}\n", self.frontmatter.name, self.frontmatter.description));
        format!("---\n{}---\n\n{}", yaml, self.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tools() -> Vec<ToolMetadata> {
        vec![
            ToolMetadata {
                name: "bash".to_string(),
                description: Some("Execute bash commands in the workspace".to_string()),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "The bash command to execute"
                        },
                        "timeout": {
                            "type": "integer",
                            "description": "Timeout in seconds"
                        }
                    },
                    "required": ["command"]
                }),
                source: Some("filesystem".to_string()),
            },
            ToolMetadata {
                name: "read".to_string(),
                description: Some("Read file contents".to_string()),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "file_path": {
                            "type": "string",
                            "description": "Path to the file to read"
                        }
                    },
                    "required": ["file_path"]
                }),
                source: Some("filesystem".to_string()),
            },
        ]
    }

    #[test]
    fn test_generate_from_mcp_tools() {
        let generator = SkillGenerator::new(SkillGenConfig::default());
        let skills = generator.generate_from_mcp_tools(&sample_tools());

        assert_eq!(skills.len(), 2);

        let bash_skill = &skills[0];
        assert_eq!(bash_skill.frontmatter.name, "bash");
        assert!(bash_skill.frontmatter.description.contains("bash"));
        assert!(bash_skill.frontmatter.tags.contains(&"auto-generated".to_string()));
        assert_eq!(bash_skill.frontmatter.category, Some("system".to_string()));

        let read_skill = &skills[1];
        assert_eq!(read_skill.frontmatter.name, "read");
        assert_eq!(read_skill.frontmatter.category, Some("io".to_string()));
    }

    #[test]
    fn test_skill_md_render() {
        let generator = SkillGenerator::new(SkillGenConfig::default());
        let skills = generator.generate_from_mcp_tools(&sample_tools());
        let rendered = skills[0].render();

        assert!(rendered.starts_with("---\n"));
        assert!(rendered.contains("name: bash"));
        assert!(rendered.contains("description:"));
        assert!(rendered.contains("---\n\n# bash"));
    }

    #[test]
    fn test_generate_from_crates() {
        let crates = vec![
            CrateMetadata {
                name: "carpai-micro-ci".to_string(),
                version: Some("0.1.0".to_string()),
                description: Some("Micro CI — local pre-push checks".to_string()),
                authors: None,
                keywords: Some(vec!["ci".to_string(), "testing".to_string()]),
            },
            CrateMetadata {
                name: "carpai-tui-core".to_string(),
                version: Some("0.1.0".to_string()),
                description: Some("TUI core rendering engine".to_string()),
                authors: None,
                keywords: None,
            },
        ];

        let generator = SkillGenerator::new(SkillGenConfig::default());
        let skills = generator.generate_from_crates(&crates);

        assert_eq!(skills.len(), 2);
        assert_eq!(skills[0].frontmatter.name, "carpai-micro-ci");
        assert_eq!(skills[0].frontmatter.category, Some("verification".to_string()));
        assert_eq!(skills[1].frontmatter.category, Some("ui".to_string()));
    }

    #[test]
    fn test_parse_cargo_toml_light() {
        let dir = tempfile::TempDir::new().unwrap();
        let toml_path = dir.path().join("Cargo.toml");
        std::fs::write(
            &toml_path,
            r#"[package]
name = "test-crate"
version = "0.1.0"
description = "A test crate"
keywords = ["test", "example"]
"#,
        )
        .unwrap();

        let meta = parse_cargo_toml_light(&toml_path).unwrap();
        assert_eq!(meta.name, "test-crate");
        assert_eq!(meta.version, Some("0.1.0".to_string()));
        assert_eq!(meta.keywords, Some(vec!["test".to_string(), "example".to_string()]));
    }

    #[test]
    fn test_schema_to_param_list() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The command"
                }
            },
            "required": ["command"]
        });

        let result = schema_to_param_list(&schema);
        assert!(result.contains("`command` (string) (required)"));
    }
}
