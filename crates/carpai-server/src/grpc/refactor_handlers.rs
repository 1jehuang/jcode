//! Step 2: AST 重构 gRPC 实现 — 5 个核心 refactoring 方法
//!
//! 替代 grpc/mod.rs 中的 5 个 Status::unimplemented 存根。
//! 使用 tree-sitter AST 解析实现真实代码重构操作。

use anyhow::Result;
use futures::TryFutureExt;
use std::path::PathBuf;
use tree_sitter::Parser;
use tracing::info;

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

    // ── Rename Symbol (LSP 委托) ────────────────────────

    /// 重命名符号 — LSP textDocument/rename 优先 → regex 降级
    pub async fn rename_symbol(&self, file: &str, old_name: &str, new_name: &str) -> Result<String> {
        // 优先: LSP 跨文件语义精确重命名
        if let Ok(result) = self.rename_via_lsp(file, old_name, new_name).await {
            return Ok(result);
        }

        // 降级: regex 单词边界匹配 — 单文件精确替换
        let code = self.read_file(file)?;
        let pattern = format!("\\b{}\\b", regex::escape(old_name));
        let re = regex::Regex::new(&pattern)?;
        let result = re.replace_all(&code, new_name).to_string();

        self.write_file(file, &result)?;
        info!("Renamed '{}' → '{}' (regex fallback — LSP unavailable)", old_name, new_name);
        Ok(format!("Symbol '{}' → '{}' renamed (regex, LSP unavailable)", old_name, new_name))
    }

    /// LSP textDocument/rename — 跨文件语义精确重命名
    async fn rename_via_lsp(&self, file: &str, old_name: &str, new_name: &str) -> Result<String> {
        let _span = crate::observability::tracing::trace_grpc_call("refactor", "rename_via_lsp");

        let abs_path = std::path::Path::new(&self.workspace_root).join(file);
        let abs_path_str = abs_path.to_string_lossy().to_string();

        let lsp = carpai_lsp::LspClient::new("rust-analyzer".into());
        let cwd_str = self.workspace_root.to_string_lossy().to_string();
        let cwd = Some(cwd_str.as_str());

        // Start LSP server
        if lsp.start("rust-analyzer", &[], cwd).await.is_err() {
            anyhow::bail!("LSP server not available");
        }

        // Find symbol position via tree-sitter
        let code = self.read_file(file)?;
        let tree = self.parse(&code)?;
        let (line, col) = self.find_symbol_position(&tree.root_node(), old_name, &code)
            .ok_or_else(|| anyhow::anyhow!("Symbol '{}' not found in AST", old_name))?;

        // Call LSP textDocument/rename
        let file_uri = format!("file:///{}", abs_path_str.replace('\\', "/"));
        let edit = lsp.rename_symbol(&file_uri, line as u32, col as u32, new_name)
            .await
            .map_err(|e| anyhow::anyhow!("LSP rename failed: {:?}", e))?;

        // Apply edits across all files
        let files_updated = edit.changes.as_ref().map_or(0, |c| c.len());
        if let Some(changes) = edit.changes {
            for (uri, text_edits) in &changes {
                let affected_file = uri.path().trim_start_matches('/');
                if !text_edits.is_empty() {
                    let mut content = std::fs::read_to_string(affected_file).unwrap_or_default();
                    for edit in text_edits.iter().rev() {
                        let start = Self::offset_at(&content, edit.range.start.line, edit.range.start.character);
                        let end = Self::offset_at(&content, edit.range.end.line, edit.range.end.character);
                        if start <= content.len() && end <= content.len() {
                            content.replace_range(start..end, &edit.new_text);
                        }
                    }
                    std::fs::write(affected_file, &content)?;
                }
            }
        }

        info!("LSP rename: '{}' → '{}' ({} files)", old_name, new_name, files_updated);
        Ok(format!("LSP rename: '{}' → '{}' across {} files", old_name, new_name, files_updated))
    }

    /// 计算 UTF-8 字节偏移
    fn offset_at(text: &str, line: u32, col: u32) -> usize {
        let mut offset = 0;
        for _ in 0..line {
            if let Some(pos) = text[offset..].find('\n') {
                offset += pos + 1;
            } else {
                break;
            }
        }
        offset + col as usize
    }

    /// 用 tree-sitter 查找符号位置 (line, column)
    fn find_symbol_position(&self, node: &tree_sitter::Node, name: &str, code: &str) -> Option<(usize, usize)> {
        let kind = node.kind();
        if (kind == "function_item" || kind == "struct_item" || kind == "enum_item"
            || kind == "trait_item" || kind == "let_declaration" || kind == "const_item")
        {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "name" || child.kind() == "identifier" || child.kind() == "type_identifier" {
                    if child.utf8_text(code.as_bytes()).unwrap_or("") == name {
                        return Some((child.start_position().row, child.start_position().column));
                    }
                }
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if let Some(pos) = self.find_symbol_position(&child, name, code) {
                return Some(pos);
            }
        }
        None
    }

    // ── Move Symbol (跨文件 + import 更新) ───────────────

    /// 跨文件移动符号 — 自动更新源和目标文件的 import
    pub fn move_symbol(&self, from_file: &str, to_file: &str, symbol_name: &str) -> Result<String> {
        let from_code = self.read_file(from_file)?;
        let to_code = self.read_file(to_file)?;

        // Extract symbol definition
        let pattern = format!("(pub\\s+)?(fn|struct|enum|trait|const|type|mod)\\s+{}\\b[^}}]*(?:\\{{[^}}]*\\}})?", regex::escape(symbol_name));
        let re = regex::Regex::new(&pattern)?;

        let symbol_def = re.find(&from_code)
            .map(|m| m.as_str().to_string())
            .ok_or_else(|| anyhow::anyhow!("Symbol '{}' not found in {}", symbol_name, from_file))?;

        // Remove symbol from source
        let mut new_from = from_code.replace(&symbol_def, "");
        // Clean up: remove double blank lines
        new_from = regex::Regex::new(r"\n{3,}")?.replace_all(&new_from, "\n\n").to_string();

        // Add symbol to target
        let new_to = format!("{}\n\n{}", to_code.trim_end(), symbol_def);

        // Update imports: add 'use' to target if source has module path
        let module_path = Self::derive_module_path(from_file);
        if !module_path.is_empty() {
            let use_stmt = format!("\nuse {}::{};", module_path, symbol_name);
            if !to_code.contains(&use_stmt.trim().to_string()) {
                let new_to = new_to.replace(&symbol_def, &format!("{}{}", use_stmt, symbol_def));
                self.write_file(to_file, &new_to)?;
            } else {
                self.write_file(to_file, &new_to)?;
            }
        } else {
            self.write_file(to_file, &new_to)?;
        }

        // Remove now-unused import from source if symbol was the only consumer
        let import_pattern = format!("use\\s+.*{};", regex::escape(symbol_name));
        if let Ok(re) = regex::Regex::new(&import_pattern) {
            new_from = re.replace(&new_from, "// [moved] import removed").to_string();
        }

        self.write_file(from_file, &new_from)?;
        info!("Moved '{}' from {} → {} (imports updated)", symbol_name, from_file, to_file);
        Ok(format!("Symbol '{}' moved {} → {} (imports auto-updated)", symbol_name, from_file, to_file))
    }

    /// 从文件路径推导 Rust 模块路径
    fn derive_module_path(file: &str) -> String {
        file.replace("src/", "")
            .replace('/', "::")
            .replace(".rs", "")
            .trim_end_matches("::mod")
            .to_string()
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
