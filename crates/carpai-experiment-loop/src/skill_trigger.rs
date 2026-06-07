//! # Skills 自动触发器
//!
//! 检测任务关键词 → 自动加载匹配的 SKILL.md 技能文件。
//!
//! ## 触发规则
//!
//! | 关键词 | 触发技能 |
//! |--------|---------|
//! | `性能`/`perf`/`优化`/`slow` | optimization |
//! | `安全`/`security`/`漏洞`/`CVE` | security |
//! | `测试`/`test`/`覆盖率` | testing |
//! | `重构`/`refactor` | refactoring |
//! | `文档`/`docs`/`readme` | documentation |
//! | `调试`/`debug`/`fix` | debugging |
//! | `部署`/`deploy`/`发布` | deployment |

use crate::program::MicroTask;
use crate::skill_gen::{SkillGenConfig, SkillGenerator, SkillMd};
use crate::program::ProgramSpec;
use std::collections::HashMap;
use std::path::PathBuf;

/// 技能触发规则
#[derive(Debug, Clone)]
pub struct SkillTrigger {
    /// 关键词列表
    pub keywords: Vec<String>,
    /// 对应技能名
    pub skill_name: String,
    /// 优先级（数字越小越优先）
    pub priority: u8,
}

/// 技能触发引擎
pub struct SkillTriggerEngine {
    triggers: Vec<SkillTrigger>,
    skill_dir: PathBuf,
}

impl SkillTriggerEngine {
    /// 创建默认引擎
    pub fn new(skill_dir: PathBuf) -> Self {
        Self {
            triggers: default_triggers(),
            skill_dir,
        }
    }

    /// 根据文本内容检测应触发的技能列表
    pub fn detect(&self, text: &str) -> Vec<String> {
        let text_lower = text.to_lowercase();
        let mut matched: Vec<(u8, String)> = Vec::new();

        for trigger in &self.triggers {
            for kw in &trigger.keywords {
                if text_lower.contains(&kw.to_lowercase()) {
                    matched.push((trigger.priority, trigger.skill_name.clone()));
                    break;
                }
            }
        }

        // 按优先级排序，去重
        matched.sort_by_key(|t| t.0);
        let mut seen = std::collections::HashSet::new();
        matched
            .into_iter()
            .filter_map(|(_, name)| {
                if seen.insert(name.clone()) { Some(name) } else { None }
            })
            .collect()
    }

    /// 根据实验目标和微任务检测应触发的技能
    pub fn detect_from_spec(&self, spec: &ProgramSpec) -> Vec<String> {
        let mut combined = String::new();
        for goal in &spec.goals {
            combined.push_str(goal);
            combined.push('\n');
        }
        for task in &spec.micro_tasks {
            combined.push_str(&task.description);
            combined.push('\n');
        }
        self.detect(&combined)
    }

    /// 列出技能目录中的可用技能
    pub fn available_skills(&self) -> Vec<String> {
        let mut skills = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.skill_dir) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    if let Some(name) = entry.file_name().to_str() {
                        if entry.path().join("SKILL.md").exists() {
                            skills.push(name.to_string());
                        }
                    }
                }
            }
        }
        skills
    }
}

/// 默认触发规则表
fn default_triggers() -> Vec<SkillTrigger> {
    vec![
        SkillTrigger {
            keywords: vec![
                "性能".into(), "perf".into(), "优化".into(), "optim".into(),
                "慢".into(), "slow".into(), "延迟".into(), "latency".into(),
                "吞吐".into(), "throughput".into(), "内存".into(), "memory".into(),
            ],
            skill_name: "optimization".into(),
            priority: 10,
        },
        SkillTrigger {
            keywords: vec![
                "安全".into(), "security".into(), "漏洞".into(), "CVE".into(),
                "注入".into(), "injection".into(), "XSS".into(), "认证".into(),
                "auth".into(), "密码".into(), "password".into(),
            ],
            skill_name: "security".into(),
            priority: 5,  // 安全优先
        },
        SkillTrigger {
            keywords: vec![
                "测试".into(), "test".into(), "覆盖率".into(), "coverage".into(),
                "单元测试".into(), "unit test".into(), "集成测试".into(),
            ],
            skill_name: "testing".into(),
            priority: 15,
        },
        SkillTrigger {
            keywords: vec![
                "重构".into(), "refactor".into(), "整理".into(),
                "简化".into(), "simplify".into(),
            ],
            skill_name: "refactoring".into(),
            priority: 20,
        },
        SkillTrigger {
            keywords: vec![
                "文档".into(), "docs".into(), "readme".into(),
                "注释".into(), "documentation".into(),
            ],
            skill_name: "documentation".into(),
            priority: 25,
        },
        SkillTrigger {
            keywords: vec![
                "调试".into(), "debug".into(), "修复".into(),
                "fix".into(), "bug".into(), "错误".into(), "error".into(),
            ],
            skill_name: "debugging".into(),
            priority: 15,
        },
        SkillTrigger {
            keywords: vec![
                "部署".into(), "deploy".into(), "发布".into(),
                "release".into(), "上线".into(), "CI/CD".into(),
            ],
            skill_name: "deployment".into(),
            priority: 30,
        },
    ]
}

/// 构建技能注入 prompt — 将匹配的技能追加到实验 prompt 中
pub fn build_skill_injection(
    spec: &ProgramSpec,
    skill_dir: &PathBuf,
) -> String {
    let engine = SkillTriggerEngine::new(skill_dir.clone());
    let triggered = engine.detect_from_spec(spec);

    if triggered.is_empty() {
        return String::new();
    }

    let available = engine.available_skills();
    let mut injection = String::new();
    injection.push_str("\n\n---\n");
    injection.push_str("## Auto-Loaded Skills\n\n");
    injection.push_str("The following skills were auto-triggered for this experiment:\n\n");

    for skill_name in &triggered {
        let trigger_info = engine.triggers.iter()
            .find(|t| &t.skill_name == skill_name)
            .map(|t| t.keywords.first().map(|s| s.as_str()).unwrap_or("?"))
            .unwrap_or("?");

        let icon = if available.contains(skill_name) { "📋" } else { "⚠️" };
        injection.push_str(&format!(
            "- {} **{}** (triggered by: `{}`)\n",
            icon, skill_name, trigger_info,
        ));

        // Try to load SKILL.md content
        let skill_file = skill_dir.join(skill_name).join("SKILL.md");
        if skill_file.exists() {
            if let Ok(content) = std::fs::read_to_string(&skill_file) {
                injection.push_str(&format!(
                    "  {}\n",
                    content.lines().take(3).collect::<Vec<_>>().join(" | ")
                ));
            }
        }
    }

    injection
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_performance_keywords() {
        let engine = SkillTriggerEngine::new(PathBuf::from(".carpai/skills"));
        let skills = engine.detect("需要优化代码性能，降低内存占用");
        assert!(skills.contains(&"optimization".to_string()));
    }

    #[test]
    fn test_detect_security_keywords() {
        let engine = SkillTriggerEngine::new(PathBuf::from(".carpai/skills"));
        let skills = engine.detect("修复XSS安全漏洞");
        assert!(skills.contains(&"security".to_string()));
        assert!(skills.contains(&"debugging".to_string()));
    }

    #[test]
    fn test_detect_multiple() {
        let engine = SkillTriggerEngine::new(PathBuf::from(".carpai/skills"));
        let skills = engine.detect("重构代码，修复bug，增加测试覆盖率");
        assert!(skills.contains(&"refactoring".to_string()));
        assert!(skills.contains(&"debugging".to_string()));
        assert!(skills.contains(&"testing".to_string()));
    }

    #[test]
    fn test_detect_none() {
        let engine = SkillTriggerEngine::new(PathBuf::from(".carpai/skills"));
        let skills = engine.detect("写一个hello world");
        assert!(skills.is_empty());
    }

    #[test]
    fn test_security_has_highest_priority() {
        let engine = SkillTriggerEngine::new(PathBuf::from(".carpai/skills"));
        let skills = engine.detect("修复安全漏洞并优化代码性能");
        // security (priority 5) should come before optimization (priority 10)
        assert_eq!(skills[0], "security");
    }
}

// ============ Socratic 对话 Prompt 模板 ============

/// 苏格拉底式对话 Prompt — Brainstorm-first
///
/// 借鉴 Superpowers 的 "你真正想解决什么问题？" 模式，
/// 在代码生成前引导 LLM 进行深层问题分析。
pub struct SocraticPrompter;

impl SocraticPrompter {
    /// 构建 Brainstorm-first 提示词
    ///
    /// 流程:
    /// 1. 反问：你真正想解决什么问题？（目标澄清）
    /// 2. 多方案：有哪些可能的解决路径？（方案枚举）
    /// 3. 分析：每条路径的优劣和风险（权衡分析）
    /// 4. 选择：推荐方案 + 理由（决策）
    /// 5. 实现：给出最小化代码变更
    pub fn build_brainstorm_prompt(goals: &[String], constraints: &[String], current_state: &str) -> String {
        let mut p = String::new();

        p.push_str("# Socratic Brainstorm: Problem Decomposition\n\n");

        // Step 1: 目标澄清
        p.push_str("## Step 1: What Problem Are You REALLY Solving?\n\n");
        p.push_str("Before writing any code, answer these questions:\n\n");
        p.push_str("- **What** is the measurable outcome we want? (be specific)\n");
        p.push_str("- **Why** is this outcome valuable? (impact)\n");
        p.push_str("- **How** will we know we've succeeded? (success criteria)\n\n");
        p.push_str("The stated goals are:\n");
        for goal in goals {
            p.push_str(&format!("- {}\n", goal));
        }

        // Step 2: 约束确认
        p.push_str("\n## Step 2: Constraints Check\n\n");
        p.push_str("These constraints CANNOT be violated:\n");
        for c in constraints {
            p.push_str(&format!("- {}\n", c));
        }

        // Step 3: 多方案枚举
        p.push_str("\n## Step 3: Solution Exploration\n\n");
        p.push_str("Propose 2-3 DISTINCT approaches:\n\n");
        p.push_str("| Approach | Mechanism | Pros | Cons | Risk |\n");
        p.push_str("|----------|-----------|------|------|------|\n");
        p.push_str("| A:       |           |      |      |      |\n");
        p.push_str("| B:       |           |      |      |      |\n");
        p.push_str("| C:       |           |      |      |      |\n\n");

        // Step 4: 当前状态
        p.push_str("## Step 4: Current State\n\n");
        p.push_str(current_state);
        p.push_str("\n\n");

        // Step 5: 决策指令
        p.push_str("## Step 5: Decision & Implementation\n\n");
        p.push_str("Choose the BEST approach from Step 3, justify your choice, ");
        p.push_str("then implement the MINIMAL code change.\n");
        p.push_str("Remember: the smallest change that moves the needle is better than a perfect refactoring.\n");

        p
    }

    /// 简版：在实验循环中使用的单轮苏格拉底 prompt
    pub fn build_socratic_iteration(
        iteration: usize,
        spec_goals: &[String],
        spec_editable: &[String],
        spec_untouchable: &[String],
        best_score: Option<f64>,
        no_improvement: usize,
    ) -> String {
        let mut p = String::new();
        p.push_str("Before generating code, think step by step:\n\n");
        p.push_str(&format!("1. What has been tried in {} iterations? ", iteration));
        p.push_str("(review history below)\n");
        p.push_str("2. Why did previous attempts fail to improve the score?\n");
        p.push_str(&format!("3. What is ONE concrete change that could improve from {:.2}?\n",
            best_score.unwrap_or(999.0)));
        p.push_str(&format!("4. Will this change introduce any side effects? (check: {})\n",
            spec_untouchable.join(", ")));
        p.push_str(&format!("5. What is the minimum edit needed? (files: {})\n\n",
            spec_editable.join(", ")));

        if no_improvement >= 3 {
            p.push_str("⚠️  **WARNING**: No improvement for 3+ iterations. ");
            p.push_str("Consider a DIFFERENT approach, not a tweak of the same idea.\n\n");
        }

        p.push_str("Now implement: ONE file, ONE change, minimal diff.\n");
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_brainstorm_prompt_structure() {
        let goals = vec!["fix compilation errors".to_string()];
        let constraints = vec!["do not modify Cargo.toml".to_string()];
        let prompt = SocraticPrompter::build_brainstorm_prompt(
            &goals, &constraints, "score: 5.0",
        );
        assert!(prompt.contains("Step 1: What Problem"));
        assert!(prompt.contains("Step 2: Constraints"));
        assert!(prompt.contains("Step 3: Solution Exploration"));
        assert!(prompt.contains("Step 4: Current State"));
        assert!(prompt.contains("Step 5: Decision"));
    }

    #[test]
    fn test_socratic_iteration_warning() {
        let prompt = SocraticPrompter::build_socratic_iteration(
            10, &[], &[], &[], Some(5.0), 0,
        );
        assert!(prompt.contains("step by step"));

        let warning_prompt = SocraticPrompter::build_socratic_iteration(
            10, &[], &[], &[], Some(5.0), 3,
        );
        assert!(warning_prompt.contains("WARNING"));
    }
}
