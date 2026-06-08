//! JoyCodeService Phase 3 — 代码编辑增强 5方法
//!
//! format_code + quick_fix + batch_refactor + infer_types + enforce_style

use anyhow::Result;
use tracing::info;

pub struct JoyCodeEdit;

impl JoyCodeEdit {
    /// 代码格式化 — cargo fmt / prettier 封装
    pub fn format_code(&self, file: &str, language: &str) -> Result<String> {
        let result = match language {
            "rust" => std::process::Command::new("cargo")
                .args(["fmt", "--", file])
                .output(),
            "python" => std::process::Command::new("black")
                .args(["--quiet", file])
                .output(),
            "javascript" | "typescript" => std::process::Command::new("prettier")
                .args(["--write", file])
                .output(),
            "go" => std::process::Command::new("gofmt")
                .args(["-w", file])
                .output(),
            _ => Ok(std::process::Output {
                status: Default::default(),
                stdout: Vec::new(),
                stderr: b"unsupported_language".to_vec(),
            }),
        };

        let (stdout, stderr, ok) = match &result {
            Ok(o) => (
                String::from_utf8_lossy(&o.stdout).to_string(),
                String::from_utf8_lossy(&o.stderr).to_string(),
                o.status.success(),
            ),
            Err(e) => (String::new(), e.to_string(), false),
        };

        info!("format_code({}/{}): ok={}", file, language, ok);
        Ok(serde_json::to_string(&serde_json::json!({
            "formatted": ok,
            "stdout": stdout,
            "stderr": stderr,
        }))?)
    }

    /// 快速修复 — cargo fix / clippy --fix
    pub fn quick_fix(&self, workspace: &str) -> Result<String> {
        let clippy = std::process::Command::new("cargo")
            .args(["clippy", "--fix", "--allow-dirty", "--allow-staged", "--quiet"])
            .current_dir(workspace)
            .output();

        let cargo_fix = std::process::Command::new("cargo")
            .args(["fix", "--allow-dirty", "--allow-staged", "--quiet"])
            .current_dir(workspace)
            .output();

        let clippy_ok = clippy.as_ref().map_or(false, |o| o.status.success());
        let fix_ok = cargo_fix.as_ref().map_or(false, |o| o.status.success());

        info!("quick_fix: clippy={}, fix={}", clippy_ok, fix_ok);
        Ok(serde_json::to_string(&serde_json::json!({
            "clippy_fix_applied": clippy_ok,
            "cargo_fix_applied": fix_ok,
        }))?)
    }

    /// 批量重构 — 调用 refactor_handlers 连环操作
    pub fn batch_refactor(&self, operations: &str) -> Result<String> {
        // operations = JSON array of {file, op, params}
        let ops: Vec<serde_json::Value> = serde_json::from_str(operations)?;
        let mut results = Vec::new();

        let ctx = crate::grpc::refactor_handlers::RefactorContext::new(".");
        for op in &ops {
            let op_type = op["op"].as_str().unwrap_or("?");
            let file = op["file"].as_str().unwrap_or("?");
            let result = match op_type {
                "extract_method" => ctx.extract_method(file,
                    op["start_line"].as_u64().unwrap_or(1) as usize,
                    op["end_line"].as_u64().unwrap_or(2) as usize,
                    op["new_name"].as_str().unwrap_or("extracted"),
                ),
                "rename" => {
                    let old = op["old_name"].as_str().unwrap_or("?");
                    let new = op["new_name"].as_str().unwrap_or("?");
                    // rename is async, run synchronously
                    tokio::runtime::Handle::current().block_on(
                        ctx.rename_symbol(file, old, new)
                    )
                }
                "encapsulate" => ctx.encapsulate_field(file,
                    op["struct_name"].as_str().unwrap_or("?"),
                    op["field_name"].as_str().unwrap_or("?"),
                ),
                _ => Ok(format!("Unknown op: {}", op_type)),
            };
            results.push(serde_json::json!({
                "op": op_type, "file": file,
                "result": result.as_ref().map(|s| s.as_str()).unwrap_or("err"),
                "ok": result.is_ok(),
            }));
        }

        info!("batch_refactor: {} operations", ops.len());
        Ok(serde_json::to_string(&results)?)
    }

    /// 类型推断 — 简单启发式 (完整需要 LLM)
    pub fn infer_types(&self, code: &str) -> Result<String> {
        let mut hints = Vec::new();

        // 检测 let x = ... 的模式，给出类型提示
        for line in code.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("let ") && !trimmed.contains(':') {
                let name = trimmed
                    .trim_start_matches("let ")
                    .split('=')
                    .next()
                    .unwrap_or("?")
                    .trim();
                let expr = trimmed.split('=').nth(1).unwrap_or("??").trim();
                let guessed_type = guess_type_from_expr(expr);
                hints.push(serde_json::json!({
                    "variable": name,
                    "inferred_type": guessed_type,
                    "line": line,
                }));
            }
        }

        Ok(serde_json::to_string(&hints)?)
    }

    /// 代码风格检查 — cargo fmt --check
    pub fn enforce_style(&self, file: &str) -> Result<String> {
        let output = std::process::Command::new("cargo")
            .args(["fmt", "--", "--check", file])
            .output()?;

        let violations = !output.status.success();
        let stdout = String::from_utf8_lossy(&output.stdout);

        Ok(serde_json::to_string(&serde_json::json!({
            "style_violations": violations,
            "details": stdout.lines().take(5).collect::<Vec<_>>(),
        }))?)
    }
}

fn guess_type_from_expr(expr: &str) -> &'static str {
    let expr = expr.trim();
    if expr.starts_with('"') || expr.starts_with("r#\"") { return "&str"; }
    if expr.contains("String::new") || expr.contains("String::from") { return "String"; }
    if expr.contains("Vec::new") || expr.starts_with("vec!") { return "Vec<T>"; }
    if expr.contains("HashMap::new") { return "HashMap<K,V>"; }
    if expr.contains("Path::new") { return "&Path"; }
    if expr.contains(".to_string()") { return "String"; }
    if expr.parse::<i64>().is_ok() { return "i32/i64"; }
    if expr.parse::<f64>().is_ok() { return "f32/f64"; }
    if expr == "true" || expr == "false" { return "bool"; }
    if expr.contains("()->") || expr.contains("||") { return "impl Fn"; }
    "unknown"
}
