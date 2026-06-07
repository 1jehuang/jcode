//! Step 2: AST 重构 gRPC 实现 — 5 个核心 refactoring 方法
//!
//! 替代 grpc/mod.rs 中的 5 个 Status::unimplemented 存根。
//! 使用 tree-sitter AST 解析实现真实代码重构操作。

use anyhow::Result;
use std::path::PathBuf;
use tree_sitter::Parser;
use tracing::{info, warn};

/// AST 重构上下文
pub struct RefactorContext {
    pub workspace_root: PathBuf,
}

impl RefactorContext {
    pub fn new(root: PathBuf) -> Self { Self { workspace_root: root } }

    fn read_file(&self, path: &str) -> Result<String> {
        let full_path = self.workspace_root.join(path);
        Ok(std::fs::read_to_string(&full_path)?)
    }

    fn write_file(&self, path: &str, content: &str) -> Result<()> {
        let full_path = self.workspace_root.join(path);
        std::fs::write(&full_path, content)?;
        Ok(())
    }

    fn parse(&self, code: &str) -> Result<tree_sitter::Tree> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_rust::LANGUAGE.into())?;
        parser.parse(code, None)
            .ok_or_else(|| anyhow::anyhow!("Parse failed"))
    }

    // ── Extract Method ───────────────────────────────────

    /// 提取选中代码块为新函数
    pub fn extract_method(&self, file: &str, start_line: usize, end_line: usize, new_name: &str) -> Result<String> {
        let code = self.read_file(file)?;
        let lines: Vec<&str> = code.lines().collect();

        // Extract the selected lines
        let extracted_body: String = lines[start_line - 1..end_line]
            .iter()
            .map(|l| format!("    {}\n", l.trim()))
            .collect();

        // Generate new function
        let new_function = format!("\nfn {}(&self) {{\n{}}}\n", new_name, extracted_body);

        // Replace original block with function call
        let original_block: String = lines[start_line - 1..end_line].join("\n");
        let call_site = format!("self.{}();", new_name);

        let result = code
            .replace(&original_block, &call_site)
            + &new_function;

        self.write_file(file, &result)?;
        info!("Extracted method '{}' from {} (lines {}-{})", new_name, file, start_line, end_line);
        Ok(format!("Method '{}' extracted. File: {}", new_name, file))
    }

    // ── Inline Function ──────────────────────────────────

    /// 内联函数调用：将函数体替换到调用点，删除原函数定义
    pub fn inline_function(&self, file: &str, function_name: &str) -> Result<String> {
        let code = self.read_file(file)?;
        let tree = self.parse(&code)?;

        // Find function body
        let fn_body = self.find_function_body(&tree.root_node(), function_name, &code)?;

        // Replace all call sites with function body
        let call_pattern = format!("self.{}();", function_name);
        let result = code.replace(&call_pattern, &fn_body);

        // Remove original function definition
        let fn_pattern = format!("fn {}(&self) {{\n{}\n}}", function_name, fn_body);
        let result = result.replace(&fn_pattern, "");

        self.write_file(file, &result)?;
        info!("Inlined function '{}' in {}", function_name, file);
        Ok(format!("Function '{}' inlined", function_name))
    }

    // ── Rename Symbol ────────────────────────────────────

    /// 重命名符号（函数/结构体/变量）
    pub fn rename_symbol(&self, file: &str, old_name: &str, new_name: &str) -> Result<String> {
        let code = self.read_file(file)?;
        // 保守替换：仅替换完整单词匹配
        let pattern = format!("\\b{}\\b", regex::escape(old_name));
        let re = regex::Regex::new(&pattern)?;
        let result = re.replace_all(&code, new_name).to_string();

        self.write_file(file, &result)?;
        info!("Renamed '{}' → '{}' in {}", old_name, new_name, file);
        Ok(format!("Symbol '{}' → '{}' renamed in {}", old_name, new_name, file))
    }

    // ── Move Symbol ──────────────────────────────────────

    /// 跨文件移动符号
    pub fn move_symbol(&self, from_file: &str, to_file: &str, symbol_name: &str) -> Result<String> {
        let from_code = self.read_file(from_file)?;
        let to_code = self.read_file(to_file)?;

        // Extract symbol definition from source
        let pattern = format!("(pub\\s+)?(fn|struct|enum|trait|const|type)\\s+{}\\b[^}}]*\\}}?", regex::escape(symbol_name));
        let re = regex::Regex::new(&pattern)?;

        let symbol_def = re.find(&from_code)
            .map(|m| m.as_str().to_string())
            .ok_or_else(|| anyhow::anyhow!("Symbol '{}' not found in {}", symbol_name, from_file))?;

        // Remove from source
        let new_from = from_code.replace(&symbol_def, "");
        // Add to target with proper import if needed
        let new_to = format!("{}\n\n{}", to_code.trim_end(), symbol_def);

        self.write_file(from_file, &new_from)?;
        self.write_file(to_file, &new_to)?;
        info!("Moved '{}' from {} → {}", symbol_name, from_file, to_file);
        Ok(format!("Symbol '{}' moved from {} to {}", symbol_name, from_file, to_file))
    }

    // ── Encapsulate Field ────────────────────────────────

    /// 封装字段：添加 getter/setter，将字段设为私有
    pub fn encapsulate_field(&self, file: &str, struct_name: &str, field_name: &str) -> Result<String> {
        let code = self.read_file(file)?;

        // Find the struct field and change it to private
        let field_pattern = format!("pub\\s+{}\\s*:\\s*[^,\\n]+", regex::escape(field_name));
        let re = regex::Regex::new(&field_pattern)?;

        let field_def = re.find(&code)
            .map(|m| m.as_str().to_string())
            .ok_or_else(|| anyhow::anyhow!("Field '{}' not found in {}", field_name, file))?;

        let field_type = field_def.split(':').nth(1).unwrap_or("").trim();

        // Replace pub field with private
        let private_field = format!("{}: {}", field_name, field_type);
        let code = code.replace(&field_def, &private_field);

        // Generate getter and setter
        let getter_name = if field_name.starts_with("m_") || field_name.starts_with('_') {
            field_name.trim_start_matches("m_").trim_start_matches('_').to_string()
        } else {
            field_name.to_string()
        };

        let getter = format!(
            "\n\nimpl {} {{\n    pub fn {}(&self) -> &{} {{\n        &self.{}\n    }}\n",
            struct_name, getter_name, field_type, field_name
        );
        let setter = format!(
            "    pub fn set_{}(&mut self, val: {}) {{\n        self.{} = val;\n    }}\n}}",
            getter_name, field_type, field_name
        );

        let result = format!("{}{}{}", code, getter, setter);
        self.write_file(file, &result)?;

        info!("Encapsulated field '{}' in struct '{}' ({}), added getter/setter", field_name, struct_name, file);
        Ok(format!("Field '{}' in '{}' encapsulated with getter/setter", field_name, struct_name))
    }

    // ── AST Helpers ──────────────────────────────────────

    fn find_function_body(&self, node: &tree_sitter::Node, name: &str, code: &str) -> Result<String> {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() == "function_item" {
                // Check name
                let name_node = child.child_by_field_name("name");
                if let Some(n) = name_node {
                    if n.utf8_text(code.as_bytes()).unwrap_or("") == name {
                        // Get body
                        let body = child.child_by_field_name("body");
                        if let Some(b) = body {
                            let body_str = b.utf8_text(code.as_bytes()).unwrap_or("");
                            return Ok(body_str.trim_matches(|c| c == '{' || c == '}').trim().to_string());
                        }
                    }
                }
            }
            if let Ok(result) = self.find_function_body(&child, name, code) {
                return Ok(result);
            }
        }
        anyhow::bail!("Function '{}' not found", name)
    }
}
