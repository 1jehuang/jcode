//! # 单文件聚焦编辑模式
//!
//! 基于 AutoResearch 的"单文件可编辑资产"模式：
//! Agent 每次迭代只修改一个文件，每次变更为原子 Git commit，
//! 形成可审计的实验日志。
//!
//! ## 核心约束
//! - **窄域聚焦**: 一次只改一个文件
//! - **原子提交**: 变更 + commit 是原子操作
//! - **可审计**: Git log = 实验日志
//! - **可回滚**: 每次 discard 即 `git reset --hard HEAD~1`
//!
//! ## Search-Replace 模式
//! 增强 `carpai-multi-file-edit` 基于行号的编辑，
//! 新增正则和精确字符串 search-replace 模式。

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 单文件编辑操作
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FocusedEditOp {
    /// 正则替换：匹配 → 替换（文件级别，所有匹配）
    RegexReplace {
        /// 正则模式
        pattern: String,
        /// 替换内容
        replacement: String,
    },
    /// 精确字符串替换（首次匹配）
    StringReplace {
        /// 搜索的字符串
        search: String,
        /// 替换为
        replace: String,
    },
    /// 行级别替换（复用 multi-file-edit 的行号语义）
    LineRangeReplace {
        /// 起始行号 (1-based)
        start_line: usize,
        /// 结束行号 (1-based, 包含)
        end_line: usize,
        /// 新内容
        new_content: String,
    },
    /// 在指定行之后插入
    InsertAfter {
        /// 目标行号 (1-based)
        line: usize,
        /// 插入内容
        content: String,
    },
    /// 删除行范围
    DeleteLines {
        /// 起始行号
        start_line: usize,
        /// 结束行号
        end_line: usize,
    },
}

/// 单文件编辑计划
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FocusedEditPlan {
    /// 目标文件（相对于 workspace root）
    pub file_path: PathBuf,
    /// 编辑操作
    pub operation: FocusedEditOp,
    /// 变更描述（将用作 Git commit message）
    pub description: String,
    /// 预期效果（可选，Agent 记录为什么做这个变更）
    pub rationale: Option<String>,
}

/// 单文件编辑结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FocusedEditResult {
    /// 是否成功应用
    pub applied: bool,
    /// 修改的文件
    pub file_path: PathBuf,
    /// 实际变更的 diff（unified format）
    pub diff: Option<String>,
    /// 操作后的文件内容（用于验证）
    pub new_content: Option<String>,
    /// 错误信息
    pub error: Option<String>,
}

/// 单文件聚焦编辑器
///
/// 封装 `carpai-multi-file-edit` 的单文件子集，
/// 增加 search-replace 模式，保证每次编辑原子可审计。
pub struct FocusedEditor {
    /// 工作区根目录
    workspace_root: PathBuf,
}

impl FocusedEditor {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self { workspace_root }
    }

    /// 应用单文件编辑
    ///
    /// 流程:
    /// 1. 读取原文件
    /// 2. 应用编辑操作生成新内容
    /// 3. 计算 diff
    /// 4. 原子写入磁盘
    /// 5. 返回结果
    pub fn apply(&self, plan: &FocusedEditPlan) -> anyhow::Result<FocusedEditResult> {
        let full_path = self.workspace_root.join(&plan.file_path);

        // Step 1: 读取原文件
        let original = std::fs::read_to_string(&full_path)
            .map_err(|e| anyhow::anyhow!("Failed to read {}: {}", full_path.display(), e))?;

        // Step 2: 应用编辑
        let new_content = match &plan.operation {
            FocusedEditOp::RegexReplace {
                pattern,
                replacement,
            } => {
                let re = Regex::new(pattern)
                    .map_err(|e| anyhow::anyhow!("Invalid regex '{}': {}", pattern, e))?;
                re.replace_all(&original, replacement.as_str()).to_string()
            }
            FocusedEditOp::StringReplace { search, replace } => {
                if !original.contains(search.as_str()) {
                    anyhow::bail!(
                        "String '{}' not found in {}",
                        search,
                        plan.file_path.display()
                    );
                }
                original.replacen(search, replace, 1)
            }
            FocusedEditOp::LineRangeReplace {
                start_line,
                end_line,
                new_content,
            } => {
                let lines: Vec<&str> = original.lines().collect();
                if *start_line < 1 || *end_line > lines.len() || *start_line > *end_line {
                    anyhow::bail!(
                        "Invalid line range {}-{} (file has {} lines)",
                        start_line,
                        end_line,
                        lines.len()
                    );
                }
                let mut result: Vec<String> = Vec::new();
                for (i, line) in lines.iter().enumerate() {
                    let line_num = i + 1;
                    if line_num == *start_line {
                        result.push(new_content.clone());
                    } else if line_num < *start_line || line_num > *end_line {
                        result.push(line.to_string());
                    }
                    // 跳过 start..=end 范围内的原有行
                }
                result.join("\n")
                    + if original.ends_with('\n') { "\n" } else { "" }
            }
            FocusedEditOp::InsertAfter { line, content } => {
                let mut lines: Vec<String> =
                    original.lines().map(|s| s.to_string()).collect();
                if *line > lines.len() {
                    anyhow::bail!(
                        "Insert after line {} but file has only {} lines",
                        line,
                        lines.len()
                    );
                }
                lines.insert(*line, content.clone());
                lines.join("\n")
                    + if original.ends_with('\n') { "\n" } else { "" }
            }
            FocusedEditOp::DeleteLines {
                start_line,
                end_line,
            } => {
                let lines: Vec<&str> = original.lines().collect();
                if *start_line < 1 || *end_line > lines.len() || *start_line > *end_line {
                    anyhow::bail!(
                        "Invalid delete range {}-{} (file has {} lines)",
                        start_line,
                        end_line,
                        lines.len()
                    );
                }
                let result: Vec<String> = lines
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| {
                        let n = i + 1;
                        n < *start_line || n > *end_line
                    })
                    .map(|(_, s)| s.to_string())
                    .collect();
                result.join("\n")
                    + if original.ends_with('\n') { "\n" } else { "" }
            }
        };

        // Step 3: 计算 diff
        let diff = compute_unified_diff(&plan.file_path, &original, &new_content);

        // Step 4: 写入磁盘
        std::fs::write(&full_path, &new_content)
            .map_err(|e| anyhow::anyhow!("Failed to write {}: {}", full_path.display(), e))?;

        // Step 5: 返回结果
        Ok(FocusedEditResult {
            applied: true,
            file_path: plan.file_path.clone(),
            diff: Some(diff),
            new_content: Some(new_content),
            error: None,
        })
    }

    /// 读取文件中匹配正则的所有行
    pub fn find_lines_matching(
        &self,
        file_path: &std::path::Path,
        pattern: &str,
    ) -> anyhow::Result<Vec<(usize, String)>> {
        let full_path = self.workspace_root.join(file_path);
        let content = std::fs::read_to_string(&full_path)?;
        let re = Regex::new(pattern)?;
        let results: Vec<(usize, String)> = content
            .lines()
            .enumerate()
            .filter(|(_, line)| re.is_match(line))
            .map(|(i, line)| (i + 1, line.to_string()))
            .collect();
        Ok(results)
    }
}

/// 计算 unified diff（简化版）
fn compute_unified_diff(file_path: &std::path::Path, original: &str, new: &str) -> String {
    let mut diff = String::new();
    diff.push_str(&format!(
        "--- a/{}\n+++ b/{}\n",
        file_path.display(),
        file_path.display()
    ));

    let old_lines: Vec<&str> = original.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();

    // 简单的逐行比较 diff
    let _max_len = old_lines.len().max(new_lines.len());
    let mut i = 0;
    let mut j = 0;
    let mut in_hunk = false;

    while i < old_lines.len() || j < new_lines.len() {
        let old_line = old_lines.get(i).map(|s| *s).unwrap_or("");
        let new_line = new_lines.get(j).map(|s| *s).unwrap_or("");

        if i < old_lines.len() && j < new_lines.len() && old_line == new_line {
            if in_hunk {
                in_hunk = false;
            }
            i += 1;
            j += 1;
        } else {
            if !in_hunk {
                diff.push_str(&format!("@@ -{},{} +{},{} @@\n", i + 1, 1, j + 1, 1));
                in_hunk = true;
            }
            if i < old_lines.len() {
                diff.push_str(&format!("-{}\n", old_line));
                i += 1;
            }
            if j < new_lines.len() {
                diff.push_str(&format!("+{}\n", new_line));
                j += 1;
            }
        }
    }

    diff
}

/// 实验日志条目 — 每次原子编辑的记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExperimentLogEntry {
    /// 迭代序号
    pub iteration: usize,
    /// 时间戳
    pub timestamp: String,
    /// 编辑计划
    pub plan: FocusedEditPlan,
    /// 编辑结果
    pub result: FocusedEditResult,
    /// 评分（应用编辑后）
    pub score: Option<f64>,
    /// 决策: keep / discard
    pub decision: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_test_file(dir: &TempDir, name: &str, content: &str) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn test_string_replace() {
        let dir = TempDir::new().unwrap();
        let content = "fn old_function() {\n    // old code\n}\n";
        create_test_file(&dir, "test.rs", content);

        let editor = FocusedEditor::new(dir.path().to_path_buf());
        let plan = FocusedEditPlan {
            file_path: PathBuf::from("test.rs"),
            operation: FocusedEditOp::StringReplace {
                search: "old_function".to_string(),
                replace: "new_function".to_string(),
            },
            description: "rename function".to_string(),
            rationale: Some("better naming".to_string()),
        };

        let result = editor.apply(&plan).unwrap();
        assert!(result.applied);
        assert!(result.diff.is_some());
        let new_content = result.new_content.unwrap();
        assert!(new_content.contains("new_function"));
        assert!(!new_content.contains("old_function"));
    }

    #[test]
    fn test_regex_replace() {
        let dir = TempDir::new().unwrap();
        let content = "let x = 1;\nlet y = 2;\nlet z = 3;\n";
        create_test_file(&dir, "test.rs", content);

        let editor = FocusedEditor::new(dir.path().to_path_buf());
        let plan = FocusedEditPlan {
            file_path: PathBuf::from("test.rs"),
            operation: FocusedEditOp::RegexReplace {
                pattern: r"let (\w) = (\d)".to_string(),
                replacement: "const $1: i32 = $2".to_string(),
            },
            description: "let to const".to_string(),
            rationale: None,
        };

        let result = editor.apply(&plan).unwrap();
        let new_content = result.new_content.unwrap();
        assert!(new_content.contains("const x: i32 = 1"));
        assert!(!new_content.contains("let x = 1"));
    }

    #[test]
    fn test_line_range_replace() {
        let dir = TempDir::new().unwrap();
        let content = "line1\nline2\nline3\nline4\n";
        create_test_file(&dir, "test.txt", content);

        let editor = FocusedEditor::new(dir.path().to_path_buf());
        let plan = FocusedEditPlan {
            file_path: PathBuf::from("test.txt"),
            operation: FocusedEditOp::LineRangeReplace {
                start_line: 2,
                end_line: 3,
                new_content: "REPLACED".to_string(),
            },
            description: "replace lines 2-3".to_string(),
            rationale: None,
        };

        let result = editor.apply(&plan).unwrap();
        let new = result.new_content.unwrap();
        assert!(new.contains("line1"));
        assert!(new.contains("REPLACED"));
        assert!(new.contains("line4"));
        assert!(!new.contains("line2"));
        assert!(!new.contains("line3"));
    }

    #[test]
    fn test_insert_after() {
        let dir = TempDir::new().unwrap();
        let content = "use std::io;\n\nfn main() {}\n";
        create_test_file(&dir, "test.rs", content);

        let editor = FocusedEditor::new(dir.path().to_path_buf());
        let plan = FocusedEditPlan {
            file_path: PathBuf::from("test.rs"),
            operation: FocusedEditOp::InsertAfter {
                line: 1,
                content: "use std::fs;".to_string(),
            },
            description: "add use std::fs".to_string(),
            rationale: None,
        };

        let result = editor.apply(&plan).unwrap();
        let new = result.new_content.unwrap();
        assert!(new.contains("use std::io;\nuse std::fs;"));
    }

    #[test]
    fn test_delete_lines() {
        let dir = TempDir::new().unwrap();
        let content = "keep\nremove1\nremove2\nkeep\n";
        create_test_file(&dir, "test.txt", content);

        let editor = FocusedEditor::new(dir.path().to_path_buf());
        let plan = FocusedEditPlan {
            file_path: PathBuf::from("test.txt"),
            operation: FocusedEditOp::DeleteLines {
                start_line: 2,
                end_line: 3,
            },
            description: "remove lines 2-3".to_string(),
            rationale: None,
        };

        let result = editor.apply(&plan).unwrap();
        let new = result.new_content.unwrap();
        let lines: Vec<&str> = new.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "keep");
        assert_eq!(lines[1], "keep");
    }
}
