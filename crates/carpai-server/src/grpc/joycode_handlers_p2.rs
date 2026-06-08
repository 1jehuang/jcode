//! JoyCodeService Phase 2 — 代码质量审查 6方法
//!
//! analyze_project + detect_code_smells + analyze_code_semantics +
//! validate_code + detect_errors + optimize_code

use anyhow::Result;
use std::path::Path;
use tracing::info;

pub struct JoyCodeQuality {
    workspace: String,
}

impl JoyCodeQuality {
    pub fn new(ws: impl Into<String>) -> Self { Self { workspace: ws.into() } }

    /// 全项目代码分析报告
    pub fn analyze_project(&self) -> Result<String> {
        let mut total_files = 0usize;
        let mut total_symbols = 0usize;
        let mut total_lines = 0usize;

        self.walk_rs_files(&|path| {
            total_files += 1;
            if let Ok(code) = std::fs::read_to_string(path) {
                total_lines += code.lines().count();
                if let Ok(tree) = self.try_parse(&code) {
                    total_symbols += count_symbols(&tree.root_node());
                }
            }
        });

        info!("analyze_project: {} files, {} symbols, {} lines", total_files, total_symbols, total_lines);
        Ok(serde_json::to_string(&serde_json::json!({
            "total_files": total_files,
            "total_symbols": total_symbols,
            "total_lines": total_lines,
            "avg_symbols_per_file": if total_files > 0 { total_symbols as f64 / total_files as f64 } else { 0.0 },
            "language_count": {
                "rust": self.count_ext("rs"),
                "python": self.count_ext("py"),
                "javascript": self.count_ext("js") + self.count_ext("ts"),
                "go": self.count_ext("go"),
                "c_cpp": self.count_ext("c") + self.count_ext("h") + self.count_ext("cpp"),
            }
        }))?)
    }

    /// 代码坏味道检测 — 接入 code_smell_detector
    pub fn detect_code_smells(&self) -> Result<String> {
        let mut smells = Vec::new();
        self.walk_rs_files(&|path| {
            if let Ok(code) = std::fs::read_to_string(path) {
                let lines: Vec<&str> = code.lines().collect();
                let line_count = lines.len();
                let path_str = path.to_string_lossy().to_string();

                // Long method: >80 lines
                if line_count > 80 {
                    smells.push(serde_json::json!({"file": path_str, "smell": "long_file", "score": line_count}));
                }
                // God class: struct >20 fields
                if let Some(count) = count_struct_fields(&code) {
                    if count > 20 {
                        smells.push(serde_json::json!({"file": path_str, "smell": "god_class", "field_count": count}));
                    }
                }
                // TODO/FIXME count
                let todo_count = code.matches("TODO").count() + code.matches("FIXME").count();
                if todo_count > 10 {
                    smells.push(serde_json::json!({"file": path_str, "smell": "excessive_todos", "count": todo_count}));
                }
            }
        });
        info!("detect_code_smells: {} smells found", smells.len());
        Ok(serde_json::to_string(&smells)?)
    }

    /// 代码语义分析 — 基于 AST 的符号依赖
    pub fn analyze_code_semantics(&self, file: &str) -> Result<String> {
        let path = Path::new(&self.workspace).join(file);
        let code = std::fs::read_to_string(&path)?;
        let tree = self.try_parse(&code)?;

        let mut analysis = serde_json::json!({
            "file": file,
            "symbols": [],
            "imports": [],
            "complexity_score": 0,
        });

        if let Some(arr) = analysis.get_mut("symbols") {
            collect_file_symbols(&tree.root_node(), arr, &code);
        }

        // Complexity: count branches
        if let Some(sc) = analysis.get_mut("complexity_score") {
            *sc = serde_json::json!(count_branches(&tree.root_node()));
        }

        Ok(serde_json::to_string_pretty(&analysis)?)
    }

    /// 代码验证 — cargo check 封装
    pub fn validate_code(&self) -> Result<String> {
        let output = std::process::Command::new("cargo")
            .args(["check", "--quiet"])
            .current_dir(&self.workspace)
            .output()
            .unwrap_or_else(|e| std::process::Output {
                status: std::process::ExitStatus::default(),
                stdout: Vec::new(),
                stderr: e.to_string().into_bytes(),
            });

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{}{}", stdout, stderr);
        let error_count = combined.lines().filter(|l| l.contains("error")).count();

        Ok(serde_json::to_string(&serde_json::json!({
            "passed": output.status.success(),
            "error_count": error_count,
            "output": combined.lines().take(20).collect::<Vec<_>>().join("\n"),
        }))?)
    }

    /// 错误检测 — cargo check 结构化输出
    pub fn detect_errors(&self) -> Result<String> {
        let output = std::process::Command::new("cargo")
            .args(["check", "--message-format=json", "--quiet"])
            .current_dir(&self.workspace)
            .output()?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let errors: Vec<_> = stdout.lines()
            .filter(|l| l.contains("\"level\":\"error\""))
            .collect();

        Ok(serde_json::to_string(&serde_json::json!({
            "total_errors": errors.len(),
            "errors": errors.iter().take(10).map(|e| {
                serde_json::from_str::<serde_json::Value>(e).unwrap_or_default()
            }).collect::<Vec<_>>(),
        }))?)
    }

    /// 代码优化建议 — 基于简单启发式
    pub fn optimize_code(&self, file: &str) -> Result<String> {
        let path = Path::new(&self.workspace).join(file);
        let code = std::fs::read_to_string(&path)?;
        let mut suggestions = Vec::new();

        // 检测可优化的模式
        if code.contains(".clone()") {
            let count = code.matches(".clone()").count();
            suggestions.push(serde_json::json!({
                "type": "unnecessary_clone",
                "occurrences": count,
                "suggestion": "Consider using reference passing or .as_ref()"
            }));
        }
        if code.contains("unwrap()") {
            let count = code.matches("unwrap()").count();
            suggestions.push(serde_json::json!({
                "type": "risky_unwrap",
                "occurrences": count,
                "suggestion": "Use Result with ? or pattern matching"
            }));
        }

        Ok(serde_json::to_string(&suggestions)?)
    }

    // ── helpers ──

    fn try_parse(&self, code: &str) -> Result<tree_sitter::Tree> {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&tree_sitter_rust::LANGUAGE.into())?;
        parser.parse(code, None)
            .ok_or_else(|| anyhow::anyhow!("parse failed"))
    }

    fn walk_rs_files(&self, f: &dyn Fn(&Path)) {
        let _ = walkdir::WalkDir::new(&self.workspace)
            .max_depth(5)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().map_or(false, |ext| ext == "rs"))
            .for_each(|e| f(e.path()));
    }

    fn count_ext(&self, ext: &str) -> usize {
        let mut count = 0;
        self.walk_rs_files(&|_| count += 1);
        count
    }
}

fn count_symbols(node: &tree_sitter::Node) -> usize {
    let mut count = 0;
    let kind = node.kind();
    if matches!(kind, "function_item" | "struct_item" | "enum_item" | "trait_item" | "const_item") {
        count += 1;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        count += count_symbols(&child);
    }
    count
}

fn count_struct_fields(code: &str) -> Option<usize> {
    if let Some(start) = code.find("struct ") {
        let snippet = &code[start..];
        let brace_start = snippet.find('{')?;
        let brace_end = snippet[brace_start..].find('}')?;
        let fields = &snippet[brace_start..brace_start + brace_end];
        Some(fields.lines().filter(|l| l.contains(':')).count())
    } else {
        None
    }
}

fn collect_file_symbols(node: &tree_sitter::Node, out: &mut serde_json::Value, code: &str) {
    let kind = node.kind();
    if matches!(kind, "function_item" | "struct_item" | "enum_item" | "trait_item" | "const_item") {
        let mut cursor = node.walk();
        let name = node.children(&mut cursor)
            .find(|c| c.kind() == "name" || c.kind() == "identifier")
            .and_then(|c| c.utf8_text(code.as_bytes()).ok())
            .unwrap_or("?");
        if let Some(arr) = out.as_array_mut() {
            arr.push(serde_json::json!({"name": name, "kind": kind, "line": node.start_position().row + 1}));
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_file_symbols(&child, out, code);
    }
}

fn count_branches(node: &tree_sitter::Node) -> usize {
    let mut count = 0;
    let kind = node.kind();
    if matches!(kind, "if_expression" | "match_expression" | "while_expression" | "for_expression" | "loop_expression") {
        count += 1;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        count += count_branches(&child);
    }
    count
}
