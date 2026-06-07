//! Phase 2: CLI 架构设计
//!
//! 根据代码库分析结果，设计 CLI 命令树、状态模型和输出格式。

use super::{AnalysisResult, CliArchitecture, CommandTreeNode, PipelineConfig, ReplConfig, StateModel};
use anyhow::Result;

/// 设计 CLI 架构
pub fn design_cli_architecture(
    config: &PipelineConfig,
    analysis: &AnalysisResult,
) -> Result<CliArchitecture> {
    let name = config
        .cli_name
        .clone()
        .unwrap_or_else(|| analysis.project_name.clone());

    // 根命令组
    let mut root = CommandTreeNode {
        name: name.clone(),
        description: format!("CLI for {} ({})", analysis.project_name, analysis.language),
        subcommands: Vec::new(),
        params: Vec::new(),
        api_binding: None,
    };

    // 为每个命令分组创建子命令
    for group in &analysis.command_groups {
        let sub = build_command_group(group, analysis);
        root.subcommands.push(sub);
    }

    // 通用子命令
    root.subcommands.push(CommandTreeNode {
        name: "version".to_string(),
        description: "Show version information".to_string(),
        subcommands: Vec::new(),
        params: Vec::new(),
        api_binding: None,
    });

    root.subcommands.push(CommandTreeNode {
        name: "help".to_string(),
        description: "Show this help message".to_string(),
        subcommands: Vec::new(),
        params: Vec::new(),
        api_binding: None,
    });

    Ok(CliArchitecture {
        name: format!("cli-{}", name.replace('_', "-")),
        command_tree: root,
        output_formats: vec![
            "text".to_string(),
            "json".to_string(),
        ],
        state_model: StateModel {
            storage: "json_file".to_string(),
            supports_undo: true,
            session_fields: vec!["current_project".to_string(), "last_output".to_string()],
        },
        repl_config: ReplConfig {
            enabled: true,
            prompt: format!("{}> ", name),
            history_path: Some(format!(".{}_history", name)),
        },
    })
}

/// 为命令分组构建子命令
fn build_command_group(group: &str, analysis: &AnalysisResult) -> CommandTreeNode {
    let desc = match group {
        "build" => "Build and compile the project",
        "verify" => "Run tests and checks",
        "config" => "Manage project configuration",
        "execute" => "Run project commands",
        _ => &format!("{} commands", group),
    };

    let mut node = CommandTreeNode {
        name: group.to_string(),
        description: desc.to_string(),
        subcommands: Vec::new(),
        params: Vec::new(),
        api_binding: None,
    };

    // 为每个匹配的 API 创建子命令
    for api in &analysis.public_apis {
        if api_matches_group(&api.name, group) {
            let mut sub = CommandTreeNode {
                name: to_kebab_case(&api.name),
                description: api.doc.clone().unwrap_or_else(|| format!("Run {}", api.name)),
                subcommands: Vec::new(),
                params: Vec::new(),
                api_binding: Some(format!("{}#{}", api.location, api.name)),
            };

            // 添加 --json 标志（所有命令）
            sub.params.push(super::CommandParam {
                name: "json".to_string(),
                param_type: "flag".to_string(),
                required: false,
                description: Some("Output in JSON format".to_string()),
                default: None,
            });

            node.subcommands.push(sub);
        }
    }

    node
}

fn api_matches_group(api_name: &str, group: &str) -> bool {
    let lower = api_name.to_lowercase();
    match group {
        "build" => lower.starts_with("build") || lower.starts_with("compile"),
        "verify" => {
            lower.starts_with("test")
                || lower.starts_with("check")
                || lower.starts_with("verify")
        }
        "config" => lower.starts_with("config") || lower.starts_with("setting"),
        "execute" => lower.starts_with("run") || lower.starts_with("exec"),
        _ => true,
    }
}

fn to_kebab_case(name: &str) -> String {
    let mut result = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                result.push('-');
            }
            result.push(c.to_lowercase().next().unwrap_or(c));
        } else {
            result.push(c);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::AnalysisResult;

    fn sample_analysis() -> AnalysisResult {
        AnalysisResult {
            project_name: "test-project".to_string(),
            language: "rust".to_string(),
            entry_points: vec!["src/main.rs".to_string()],
            public_apis: vec![
                super::super::ApiDescriptor {
                    name: "build_project".to_string(),
                    kind: "function".to_string(),
                    location: "src/build.rs".to_string(),
                    params: Vec::new(),
                    return_type: None,
                    doc: Some("Build the project from source".to_string()),
                },
                super::super::ApiDescriptor {
                    name: "run_tests".to_string(),
                    kind: "function".to_string(),
                    location: "src/test.rs".to_string(),
                    params: Vec::new(),
                    return_type: None,
                    doc: None,
                },
            ],
            command_groups: vec!["build".to_string(), "verify".to_string()],
            config_files: vec!["Cargo.toml".to_string()],
            data_models: Vec::new(),
        }
    }

    #[test]
    fn test_design_cli_architecture() {
        let config = PipelineConfig::default();
        let analysis = sample_analysis();
        let arch = design_cli_architecture(&config, &analysis).unwrap();

        assert!(arch.name.starts_with("cli-"));
        assert_eq!(arch.output_formats, vec!["text", "json"]);
        assert!(arch.state_model.supports_undo);
        assert!(arch.repl_config.enabled);
    }

    #[test]
    fn test_to_kebab_case() {
        assert_eq!(to_kebab_case("buildProject"), "build-project");
        assert_eq!(to_kebab_case("runTests"), "run-tests");
        assert_eq!(to_kebab_case("simple"), "simple");
    }
}
