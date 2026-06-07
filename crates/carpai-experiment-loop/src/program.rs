//! # carpai-program.md 协议解析器
//!
//! AutoResearch 风格的实验协议格式。人类编写 `carpai-program.md`，
//! 定义实验目标、可编辑文件、评分规则和停止条件。
//!
//! ## 协议文件格式
//!
//! ```markdown
//! # 实验名称
//!
//! ## 目标 (Goals)
//! - 降低 cargo check 的错误数到 0
//! - 消除所有 clippy warnings
//!
//! ## 可编辑文件 (Editable)
//! - src/lib.rs
//! - src/main.rs
//!
//! ## 不可触碰 (Untouchable)
//! - Cargo.toml
//! - crates/*/Cargo.toml
//!
//! ## 评分规则 (Scoring)
//! type: cargo-check
//! metric: error_count
//! direction: lower
//!
//! ## 停止条件 (Stop)
//! max_iterations: 20
//! target_score: 0
//!
//! ## 时间预算 (Budget)
//! per_iteration_seconds: 120
//! ```

use regex::Regex;
use serde::{Deserialize, Serialize};

/// 解析错误
#[derive(Debug, thiserror::Error)]
pub enum ProgramParseError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Missing required section: {0}")]
    MissingSection(String),
    #[error("Invalid scoring rule: {0}")]
    InvalidScoring(String),
    #[error("Invalid stop condition: {0}")]
    InvalidStopCondition(String),
}

/// 完整的实验协议
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramSpec {
    /// 实验名称
    pub title: String,
    /// 实验目标（自然语言描述）
    pub goals: Vec<String>,
    /// 可编辑文件列表（glob 模式）
    pub editable: Vec<String>,
    /// 禁止修改的文件列表（glob 模式）
    pub untouchable: Vec<String>,
    /// 评分规则
    pub scoring: ScoringRule,
    /// 停止条件
    pub stop: StopCondition,
    /// 时间预算
    pub budget: TimeBudget,
    /// 铁律（不可协商的约束，可选）
    #[serde(default)]
    pub iron_laws: IronLaws,
    /// 微任务列表（细粒度规划，可选）
    #[serde(default)]
    pub micro_tasks: Vec<MicroTask>,
}

/// 铁律（Iron Laws）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IronLaws {
    pub enforce_gate: bool,
    pub red_flags: Vec<RedFlag>,
    #[serde(default)]
    pub gate_commands: Vec<String>,
    pub enforce_tdd: bool,
    #[serde(default)]
    pub banned_excuses: Vec<String>,
}

/// Red Flag
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedFlag {
    pub pattern: String,
    pub severity: RedFlagSeverity,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum RedFlagSeverity {
    Warn,
    Block,
}

/// 微任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicroTask {
    pub id: String,
    pub description: String,
    pub target_file: Option<String>,
    #[serde(default)]
    pub verification: Vec<VerificationStep>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub estimated_steps: Option<usize>,
}

/// 验证步骤
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationStep {
    pub description: String,
    pub command: String,
    pub success_criteria: String,
    #[serde(default = "default_true")]
    pub blocking: bool,
}

fn default_true() -> bool {
    true
}

impl Default for IronLaws {
    fn default() -> Self {
        Self {
            enforce_gate: true,
            red_flags: default_red_flags(),
            gate_commands: vec![],
            enforce_tdd: false,
            banned_excuses: vec![],
        }
    }
}

/// 默认 Red Flag 表（使用正则字符串，避免 r"..." 原始字符串触发 Rust 2024 前缀检测）
pub fn default_red_flags() -> Vec<RedFlag> {
    vec![
        RedFlag {
            pattern: "(?i)(应该|可能|看起来|probably|seems|should).*(通过|工作|ok|pass|work)".to_string(),
            severity: RedFlagSeverity::Block,
            reason: String::from("模糊措辞 — 必须运行验证命令，不能猜测"),
        },
        RedFlag {
            pattern: "(?i)(之前.*通过|之前.*ok|上一次.*成功|cached|earlier) ".to_string(),
            severity: RedFlagSeverity::Block,
            reason: String::from("依赖历史结果 — 必须重新运行验证"),
        },
        RedFlag {
            pattern: "(?i)(linter.*通过|lint.*ok|only.*lint) ".to_string(),
            severity: RedFlagSeverity::Warn,
            reason: String::from("部分验证 — Linter 不等于完整构建/测试"),
        },
        RedFlag {
            pattern: "(?i)(agent.*报告|agent.*成功|sub.*agent.*ok)".to_string(),
            severity: RedFlagSeverity::Block,
            reason: String::from("盲目信任子代理 — 必须独立验证"),
        },
        RedFlag {
            pattern: "(?i)(就这一次|special.*case|我很累了|tired|自信)".to_string(),
            severity: RedFlagSeverity::Block,
            reason: String::from("合理化借口 — 没有例外，验证是强制要求"),
        },
        RedFlag {
            pattern: "(?i)(完成!|done!|搞定|perfect!|太好了)".to_string(),
            severity: RedFlagSeverity::Warn,
            reason: String::from("过早庆祝 — 在验证前表达满意度"),
        },
    ]
}

/// 评分规则
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoringRule {
    /// 评分类型: cargo-check, cargo-clippy, cargo-test, custom-command, frontend-visual, full-stack
    pub score_type: ScoreType,
    /// 度量指标名称
    pub metric: String,
    /// 优化方向: lower=越小越好, higher=越大越好
    pub direction: ScoreDirection,
    /// 自定义命令（当 score_type=custom-command/前端base_url）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// P1: 前端视觉评分并行开关（FullStack 模式下同时运行后端+前端评分）
    #[serde(default)]
    pub enable_frontend: bool,
    /// P2: 视觉回归基线对比开关
    #[serde(default)]
    pub enable_regression: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ScoreType {
    CargoCheck,
    CargoClippy,
    CargoTest,
    CustomCommand,
    /// P1: 前端视觉评分 — 打开浏览器检查页面健康度
    FrontendVisual,
    /// P2: 前后端联合评分 — 编译检查 + 前端验证
    FullStack,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ScoreDirection {
    Lower,
    Higher,
}

/// 停止条件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopCondition {
    /// 最大迭代次数
    #[serde(default)]
    pub max_iterations: Option<usize>,
    /// 目标分值（达到即停止）
    #[serde(default)]
    pub target_score: Option<f64>,
    /// 连续无改善次数（早停）
    #[serde(default)]
    pub early_stop_rounds: Option<usize>,
    /// 最长运行时间（分钟）
    #[serde(default)]
    pub max_minutes: Option<u64>,
}

/// 时间预算
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeBudget {
    /// 每次迭代时间上限（秒）
    pub per_iteration_seconds: u64,
}

impl Default for TimeBudget {
    fn default() -> Self {
        Self {
            per_iteration_seconds: 300,
        }
    }
}

impl Default for StopCondition {
    fn default() -> Self {
        Self {
            max_iterations: Some(50),
            target_score: None,
            early_stop_rounds: Some(5),
            max_minutes: None,
        }
    }
}

impl ProgramSpec {
    /// 从 markdown 文本解析实验协议
    pub fn from_markdown(content: &str) -> Result<Self, ProgramParseError> {
        let title = extract_section_title(content).unwrap_or_else(|| "Unnamed Experiment".to_string());
        let goals = extract_list_section(content, "目标")
            .or_else(|| extract_list_section(content, "Goals"))
            .ok_or_else(|| ProgramParseError::MissingSection("Goals".to_string()))?;
        let editable = extract_list_section(content, "可编辑文件")
            .or_else(|| extract_list_section(content, "Editable"))
            .ok_or_else(|| ProgramParseError::MissingSection("Editable".to_string()))?;
        let untouchable = extract_list_section(content, "不可触碰")
            .or_else(|| extract_list_section(content, "Untouchable"))
            .unwrap_or_default();
        let scoring = extract_scoring(content)?;
        let stop = extract_stop_condition(content)?;
        let budget = extract_budget(content).unwrap_or_default();

        Ok(Self {
            title,
            goals,
            editable,
            untouchable,
            scoring,
            stop,
            budget,
            iron_laws: IronLaws::default(),
            micro_tasks: Vec::new(),
        })
    }

    /// 从文件读取实验协议
    pub fn from_file(path: &str) -> Result<Self, ProgramParseError> {
        let content = std::fs::read_to_string(path)?;
        Self::from_markdown(&content)
    }

    /// 判断文件是否在可编辑列表中
    pub fn is_editable(&self, file_path: &str) -> bool {
        self.editable
            .iter()
            .any(|pattern| glob_match(pattern, file_path))
    }

    /// 判断文件是否在禁止修改列表中
    pub fn is_untouchable(&self, file_path: &str) -> bool {
        self.untouchable
            .iter()
            .any(|pattern| glob_match(pattern, file_path))
    }
}

// ============ 解析辅助函数 ============

/// 从 markdown 中提取第一个 `# ` 标题
fn extract_section_title(content: &str) -> Option<String> {
    let re = Regex::new(r"^#\s+(.+)$").ok()?;
    content
        .lines()
        .find_map(|line| re.captures(line).map(|cap| cap[1].trim().to_string()))
}

/// 从 markdown 中提取 `## 标题` 下的列表项（`- item`）
fn extract_list_section(content: &str, section_name: &str) -> Option<Vec<String>> {
    let re = Regex::new(&format!(r"(?im)^##\s+{}\s*$", regex::escape(section_name))).ok()?;
    let start_match = re.find(content)?;
    let section_start = start_match.end();

    // 找到下一个 `## ` 作为结束
    let next_section = content[section_start..]
        .find("\n## ")
        .map(|pos| section_start + pos)
        .unwrap_or(content.len());

    let section_content = &content[section_start..next_section];

    let items: Vec<String> = section_content
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("- ")
                .or_else(|| line.trim().strip_prefix("* "))
                .map(|s| s.trim().to_string())
        })
        .filter(|s| !s.is_empty())
        .collect();

    if items.is_empty() { None } else { Some(items) }
}

/// 从 markdown 中提取 `## 评分规则` 或 `## Scoring` 下的键值对
fn extract_scoring(content: &str) -> Result<ScoringRule, ProgramParseError> {
    let section = extract_kv_section(content, "评分规则")
        .or_else(|| extract_kv_section(content, "Scoring"))
        .ok_or_else(|| ProgramParseError::MissingSection("Scoring".to_string()))?;

    let score_type = match section.get("type").map(|s| s.as_str()) {
        Some("cargo-check") => ScoreType::CargoCheck,
        Some("cargo-clippy") => ScoreType::CargoClippy,
        Some("cargo-test") => ScoreType::CargoTest,
        Some("custom-command") => ScoreType::CustomCommand,
        Some("frontend-visual") => ScoreType::FrontendVisual,
        Some("full-stack") => ScoreType::FullStack,
        Some(other) => {
            return Err(ProgramParseError::InvalidScoring(format!(
                "Unknown score type: {}",
                other
            )))
        }
        None => ScoreType::CargoCheck,
    };

    let metric = section
        .get("metric")
        .cloned()
        .unwrap_or_else(|| "error_count".to_string());

    let direction = match section.get("direction").map(|s| s.as_str()) {
        Some("lower") => ScoreDirection::Lower,
        Some("higher") => ScoreDirection::Higher,
        Some(other) => {
            return Err(ProgramParseError::InvalidScoring(format!(
                "Unknown direction: {} (expected 'lower' or 'higher')",
                other
            )))
        }
        None => ScoreDirection::Lower,
    };

    let command = section.get("command").cloned();

    Ok(ScoringRule {
        score_type,
        metric,
        direction,
        command,
        enable_frontend: false,
        enable_regression: false,
    })
}

/// 从 markdown 中提取 `## 停止条件` 或 `## Stop` 下的键值对
fn extract_stop_condition(content: &str) -> Result<StopCondition, ProgramParseError> {
    let section = extract_kv_section(content, "停止条件")
        .or_else(|| extract_kv_section(content, "Stop"))
        .ok_or_else(|| ProgramParseError::MissingSection("Stop".to_string()))?;

    let max_iterations = section
        .get("max_iterations")
        .and_then(|v| v.parse::<usize>().ok());

    let target_score = section
        .get("target_score")
        .and_then(|v| v.parse::<f64>().ok());

    let early_stop_rounds = section
        .get("early_stop_rounds")
        .and_then(|v| v.parse::<usize>().ok());

    let max_minutes = section
        .get("max_minutes")
        .and_then(|v| v.parse::<u64>().ok());

    Ok(StopCondition {
        max_iterations,
        target_score,
        early_stop_rounds,
        max_minutes,
    })
}

/// 从 markdown 中提取 `## 时间预算` 或 `## Budget` 下的键值对
fn extract_budget(content: &str) -> Option<TimeBudget> {
    let section = extract_kv_section(content, "时间预算")
        .or_else(|| extract_kv_section(content, "Budget"))?;

    let per_iteration_seconds = section
        .get("per_iteration_seconds")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(300);

    Some(TimeBudget {
        per_iteration_seconds,
    })
}

/// 通用 KV 解析：从 `## 标题` 下的 `key: value` 格式中提取键值对
fn extract_kv_section(content: &str, section_name: &str) -> Option<std::collections::HashMap<String, String>> {
    let re = Regex::new(&format!(r"(?im)^##\s+{}\s*$", regex::escape(section_name))).ok()?;
    let start_match = re.find(content)?;
    let section_start = start_match.end();

    let next_section = content[section_start..]
        .find("\n## ")
        .map(|pos| section_start + pos)
        .unwrap_or(content.len());

    let section_content = &content[section_start..next_section];

    let mut map = std::collections::HashMap::new();
    for line in section_content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once(':') {
            map.insert(key.trim().to_string(), value.trim().to_string());
        }
    }

    if map.is_empty() { None } else { Some(map) }
}

/// 简单 glob 匹配：支持 *（任意字符）和 **（递归通配）
fn glob_match(pattern: &str, path: &str) -> bool {
    let re_str = pattern
        .replace("**", "___DOUBLESTAR___")
        .replace('*', "[^/]*")
        .replace("___DOUBLESTAR___", ".*");
    let re_str = format!("^{}$", re_str);
    Regex::new(&re_str).map(|re| re.is_match(path)).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PROGRAM: &str = r##"
# 修复所有编译错误

## 目标
- 消除 cargo check 的所有 error
- 让项目可以正常编译

## 可编辑文件
- src/lib.rs
- src/main.rs
- crates/*/src/*.rs

## 不可触碰
- Cargo.toml
- Cargo.lock

## 评分规则
type: cargo-check
metric: error_count
direction: lower

## 停止条件
max_iterations: 20
target_score: 0
early_stop_rounds: 5
max_minutes: 60

## 时间预算
per_iteration_seconds: 120
"##;

    #[test]
    fn test_parse_full_program() {
        let spec = ProgramSpec::from_markdown(SAMPLE_PROGRAM).unwrap();
        assert_eq!(spec.title, "修复所有编译错误");
        assert_eq!(spec.goals.len(), 2);
        assert_eq!(spec.editable.len(), 3);
        assert_eq!(spec.untouchable.len(), 2);
        assert_eq!(spec.scoring.score_type, ScoreType::CargoCheck);
        assert_eq!(spec.scoring.metric, "error_count");
        assert_eq!(spec.scoring.direction, ScoreDirection::Lower);
        assert_eq!(spec.stop.max_iterations, Some(20));
        assert_eq!(spec.stop.target_score, Some(0.0));
        assert_eq!(spec.stop.early_stop_rounds, Some(5));
        assert_eq!(spec.budget.per_iteration_seconds, 120);
    }

    #[test]
    fn test_glob_match() {
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(glob_match("src/*.rs", "src/main.rs"));
        assert!(!glob_match("src/*.rs", "src/sub/mod.rs"));
        assert!(glob_match("crates/*/src/*.rs", "crates/foo/src/bar.rs"));
        assert!(!glob_match("Cargo.toml", "src/lib.rs"));
    }

    #[test]
    fn test_is_editable() {
        let spec = ProgramSpec::from_markdown(SAMPLE_PROGRAM).unwrap();
        assert!(spec.is_editable("src/lib.rs"));
        assert!(spec.is_editable("src/main.rs"));
        assert!(spec.is_editable("crates/carpai-core/src/lib.rs"));
        assert!(!spec.is_editable("Cargo.toml"));
        assert!(!spec.is_editable("README.md"));
    }

    #[test]
    fn test_parse_minimal() {
        let minimal = r##"
# 最小协议

## 目标
- 测试

## 可编辑文件
- src/main.rs

## 评分规则
type: cargo-check
metric: error_count
direction: lower

## 停止条件
max_iterations: 10
"##;
        let spec = ProgramSpec::from_markdown(minimal).unwrap();
        assert_eq!(spec.stop.max_iterations, Some(10));
        assert!(spec.untouchable.is_empty());
    }
}
