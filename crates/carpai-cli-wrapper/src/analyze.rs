//! Phase 1: 代码库分析
//!
//! 扫描目标代码库，识别语言、公共API、入口点、数据模型和命令分组建议。

use super::{AnalysisResult, ApiDescriptor, PipelineConfig};
use anyhow::Result;
use std::path::PathBuf;

/// 分析目标代码库
pub fn analyze_codebase(config: &PipelineConfig) -> Result<AnalysisResult> {
    let path = &config.target_path;
    let language = detect_language(path);

    let project_name = config
        .cli_name
        .clone()
        .unwrap_or_else(|| extract_project_name(path));

    let entry_points = find_entry_points(path, &language);
    let public_apis = find_public_apis(path, &language);
    let command_groups = suggest_command_groups(&public_apis);
    let config_files = find_config_files(path);
    let data_models = find_data_models(path, &language);

    Ok(AnalysisResult {
        project_name,
        language,
        entry_points,
        public_apis,
        command_groups,
        config_files,
        data_models,
    })
}

/// 检测编程语言
fn detect_language(path: &PathBuf) -> String {
    // 检查 Cargo.toml → Rust
    if path.join("Cargo.toml").exists() {
        return "rust".to_string();
    }
    // 检查 package.json → JavaScript/TypeScript
    if path.join("package.json").exists() {
        if path.join("tsconfig.json").exists() {
            return "typescript".to_string();
        }
        return "javascript".to_string();
    }
    // 检查 pyproject.toml / setup.py → Python
    if path.join("pyproject.toml").exists() || path.join("setup.py").exists() {
        return "python".to_string();
    }
    // 检查 go.mod → Go
    if path.join("go.mod").exists() {
        return "go".to_string();
    }
    // 检查 .csproj → C#
    if path.glob("*.csproj").ok().map_or(false, |mut g| g.next().is_some()) {
        return "csharp".to_string();
    }

    "unknown".to_string()
}

/// 提取项目名称
fn extract_project_name(path: &PathBuf) -> String {
    // 从目录名推断
    path.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unnamed".to_string())
        .replace('-', "_")
        .replace(' ', "_")
}

/// 查找入口点
fn find_entry_points(path: &PathBuf, language: &str) -> Vec<String> {
    let mut entries = Vec::new();

    match language {
        "rust" => {
            if path.join("src/main.rs").exists() {
                entries.push("src/main.rs".to_string());
            }
            // Workspace 成员
            if path.join("Cargo.toml").exists() {
                if let Ok(content) = std::fs::read_to_string(path.join("Cargo.toml")) {
                    for line in content.lines() {
                        // 检测 [[bin]] 段
                        if line.contains("[[bin]]") || line.contains("path =") {
                            entries.push("src/main.rs".to_string());
                            break;
                        }
                    }
                }
            }
        }
        "python" => {
            if path.join("main.py").exists() {
                entries.push("main.py".to_string());
            }
            if path.join("app.py").exists() {
                entries.push("app.py".to_string());
            }
        }
        "javascript" | "typescript" => {
            if path.join("index.js").exists() {
                entries.push("index.js".to_string());
            }
            if path.join("src/index.js").exists() {
                entries.push("src/index.js".to_string());
            }
        }
        "go" => {
            if path.join("main.go").exists() {
                entries.push("main.go".to_string());
            }
            if path.join("cmd").exists() {
                entries.push("cmd/".to_string());
            }
        }
        _ => {}
    }

    entries
}

/// 查找公共 API
fn find_public_apis(path: &PathBuf, language: &str) -> Vec<ApiDescriptor> {
    let mut apis = Vec::new();
    let src_dir = path.join("src");

    if !src_dir.exists() {
        return apis;
    }

    match language {
        "rust" => {
            // 扫描 src/ 下的 .rs 文件，提取 pub fn / pub struct
            if let Ok(entries) = std::fs::read_dir(&src_dir) {
                for entry in entries.flatten() {
                    let file_path = entry.path();
                    if file_path.extension().map_or(false, |ext| ext == "rs") {
                        if let Ok(content) = std::fs::read_to_string(&file_path) {
                            for line in content.lines() {
                                let trimmed = line.trim();
                                if trimmed.starts_with("pub fn ") {
                                    let name = trimmed
                                        .strip_prefix("pub fn ")
                                        .and_then(|s| s.split('(').next())
                                        .unwrap_or("unknown");
                                    apis.push(ApiDescriptor {
                                        name: name.to_string(),
                                        kind: "function".to_string(),
                                        location: file_path
                                            .strip_prefix(path)
                                            .unwrap_or(&file_path)
                                            .display()
                                            .to_string(),
                                        params: Vec::new(),
                                        return_type: None,
                                        doc: None,
                                    });
                                } else if trimmed.starts_with("pub struct ") {
                                    let name = trimmed
                                        .strip_prefix("pub struct ")
                                        .and_then(|s| s.split(|c| c == '{' || c == '<' || c == '(')
                                            .next())
                                        .unwrap_or("unknown");
                                    apis.push(ApiDescriptor {
                                        name: name.to_string(),
                                        kind: "struct".to_string(),
                                        location: file_path
                                            .strip_prefix(path)
                                            .unwrap_or(&file_path)
                                            .display()
                                            .to_string(),
                                        params: Vec::new(),
                                        return_type: None,
                                        doc: None,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {
            // 其他语言的简化处理：添加占位 API
            apis.push(ApiDescriptor {
                name: "main".to_string(),
                kind: "function".to_string(),
                location: "src/".to_string(),
                params: Vec::new(),
                return_type: None,
                doc: Some("Main entry point".to_string()),
            });
        }
    }

    apis
}

/// 根据 API 建议命令分组
fn suggest_command_groups(apis: &[ApiDescriptor]) -> Vec<String> {
    let mut groups = Vec::new();

    // 基于 API 名称推断分组
    for api in apis {
        let name_lower = api.name.to_lowercase();
        if name_lower.starts_with("build") || name_lower.starts_with("compile") {
            if !groups.contains(&"build".to_string()) {
                groups.push("build".to_string());
            }
        } else if name_lower.starts_with("test") || name_lower.starts_with("check") {
            if !groups.contains(&"verify".to_string()) {
                groups.push("verify".to_string());
            }
        } else if name_lower.starts_with("config") || name_lower.starts_with("setting") {
            if !groups.contains(&"config".to_string()) {
                groups.push("config".to_string());
            }
        } else if name_lower.starts_with("run") || name_lower.starts_with("exec") {
            if !groups.contains(&"execute".to_string()) {
                groups.push("execute".to_string());
            }
        }
    }

    // 默认至少有一个 "core" 命令组
    if groups.is_empty() {
        groups.push("core".to_string());
    }

    groups
}

/// 查找配置文件
fn find_config_files(path: &PathBuf) -> Vec<String> {
    let config_names = vec![
        "Cargo.toml", "package.json", "pyproject.toml", "setup.py",
        "go.mod", "config.toml", "config.yaml", "config.json",
        ".env", ".env.example", "Makefile", "Dockerfile",
    ];

    config_names
        .into_iter()
        .filter(|name| path.join(name).exists())
        .map(|s| s.to_string())
        .collect()
}

/// 查找数据模型
fn find_data_models(path: &PathBuf, language: &str) -> Vec<String> {
    let mut models = Vec::new();

    match language {
        "rust" => {
            let src_dir = path.join("src");
            if src_dir.exists() {
                if let Ok(entries) = std::fs::read_dir(&src_dir) {
                    for entry in entries.flatten() {
                        let file_path = entry.path();
                        if file_path.extension().map_or(false, |ext| ext == "rs") {
                            if let Ok(content) = std::fs::read_to_string(&file_path) {
                                for line in content.lines() {
                                    if line.trim().starts_with("pub struct ")
                                        || line.trim().starts_with("pub enum ")
                                    {
                                        let name = line.split_whitespace().nth(2).unwrap_or("");
                                        if !name.is_empty() && !name.starts_with('<') {
                                            models.push(name.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    models
}

/// 给 PathBuf 添加 glob 辅助
trait GlobExt {
    fn glob(&self, pattern: &str) -> std::io::Result<std::vec::IntoIter<PathBuf>>;
}

impl GlobExt for PathBuf {
    fn glob(&self, pattern: &str) -> std::io::Result<std::vec::IntoIter<PathBuf>> {
        let full_pattern = self.join(pattern);
        // 简化的 glob 实现：只支持 *.ext 模式
        let ext = pattern.trim_start_matches("*.");
        let mut results = Vec::new();
        if full_pattern.parent().map_or(false, |p| p.exists()) {
            if let Ok(entries) = std::fs::read_dir(full_pattern.parent().unwrap()) {
                for entry in entries.flatten() {
                    if entry
                        .path()
                        .extension()
                        .map_or(false, |e| e == ext)
                    {
                        results.push(entry.path());
                    }
                }
            }
        }
        Ok(results.into_iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_language_rust() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"test\"").unwrap();
        assert_eq!(detect_language(&dir.path().to_path_buf()), "rust");
    }

    #[test]
    fn test_extract_project_name() {
        let path = PathBuf::from("/path/to/my-project");
        assert_eq!(extract_project_name(&path), "my_project");
    }

    #[test]
    fn test_extract_project_name_unknown() {
        let path = PathBuf::from("");
        assert_eq!(extract_project_name(&path), "unnamed");
    }
}
