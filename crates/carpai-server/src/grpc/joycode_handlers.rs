//! JoyCodeService Phase 1 — IDE 核心交互 6方法
//!
//! code_lens + semantic_tokens + parse_ast + resolve_symbols
//! + hover_info(已有) + goto_definition(已有)
//!
//! 替代 grpc/grpc/mod.rs 中的 Status::unimplemented 存根。

use anyhow::Result;
use std::path::Path;
use tracing::info;

/// JoyCode IDE handler — Lapce 前端 gRPC 接口
pub struct JoyCodeHandler {
    workspace: String,
}

impl JoyCodeHandler {
    pub fn new(workspace: impl Into<String>) -> Self {
        Self { workspace: workspace.into() }
    }

    fn read_file(&self, file: &str) -> Result<String> {
        Ok(std::fs::read_to_string(Path::new(&self.workspace).join(file))?)
    }

    fn parse_ast_tree(&self, file: &str) -> Result<(tree_sitter::Tree, String)> {
        let code = self.read_file(file)?;
        let mut parser = tree_sitter::Parser::new();
        let lang = match file.rsplit('.').next().unwrap_or("rs") {
            "rs" => tree_sitter_rust::LANGUAGE.into(),
            "py" => tree_sitter_python::LANGUAGE.into(),
            "js" | "ts" | "tsx" | "jsx" => tree_sitter_javascript::LANGUAGE.into(),
            "go" => tree_sitter_go::LANGUAGE.into(),
            "c" | "h" => tree_sitter_c::LANGUAGE.into(),
            _ => tree_sitter_rust::LANGUAGE.into(),
        };
        parser.set_language(&lang)?;
        let tree = parser.parse(&code, None)
            .ok_or_else(|| anyhow::anyhow!("Failed to parse {}", file))?;
        Ok((tree, code))
    }

    // ═══════════════════════════════════════════════════════
    // 1. code_lens — 符号引用计数 (Lapce: inline hints)
    // ═══════════════════════════════════════════════════════

    pub fn code_lens(&self, file: &str) -> Result<Vec<CodeLensInfo>> {
        let (tree, code) = self.parse_ast_tree(file)?;
        let mut lenses = Vec::new();

        collect_code_lens(&tree.root_node(), &code, &mut lenses);
        info!("code_lens: {} symbols in {}", lenses.len(), file);
        Ok(lenses)
    }

    // ═══════════════════════════════════════════════════════
    // 2. semantic_tokens — syntax 高亮数据 (Lapce: 着色)
    // ═══════════════════════════════════════════════════════

    pub fn semantic_tokens(&self, file: &str) -> Result<Vec<SemanticToken>> {
        let (tree, code) = self.parse_ast_tree(file)?;
        let mut tokens = Vec::new();

        collect_semantic_tokens(&tree.root_node(), &code, &mut tokens, 0);
        info!("semantic_tokens: {} tokens in {}", tokens.len(), file);
        Ok(tokens)
    }

    // ═══════════════════════════════════════════════════════
    // 3. parse_ast — 完整 AST (Lapce: 语法树视图)
    // ═══════════════════════════════════════════════════════

    pub fn parse_ast(&self, file: &str) -> Result<String> {
        let (_tree, code) = self.parse_ast_tree(file)?;
        // 返回简化的 AST JSON 表示
        let node = tree_ast_to_json(&_tree.root_node(), &code, 0);
        Ok(serde_json::to_string_pretty(&node)?)
    }

    // ═══════════════════════════════════════════════════════
    // 4. resolve_symbols — 符号解析 (Lapce: 符号表)
    // ═══════════════════════════════════════════════════════

    pub fn resolve_symbols(&self, file: &str) -> Result<Vec<ResolvedSymbol>> {
        let (tree, code) = self.parse_ast_tree(file)?;
        let mut symbols = Vec::new();

        collect_symbols(&tree.root_node(), &code, &mut symbols);
        info!("resolve_symbols: {} symbols in {}", symbols.len(), file);
        Ok(symbols)
    }
}

// ═══════════════════════════════════════════════════════════
// 辅助类型
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, serde::Serialize)]
pub struct CodeLensInfo {
    pub symbol: String,
    pub kind: String,
    pub line: usize,
    pub reference_count: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SemanticToken {
    pub token: String,
    pub kind: String,          // keyword/identifier/string/comment/operator
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ResolvedSymbol {
    pub name: String,
    pub kind: String,          // function/struct/enum/trait/variable/const
    pub line: usize,
    pub col: usize,
    pub visibility: String,    // pub/private
    pub signature: String,     // 函数签名或类型声明
}

// ═══════════════════════════════════════════════════════════
// tree-sitter 遍历辅助函数
// ═══════════════════════════════════════════════════════════

fn collect_code_lens(
    node: &tree_sitter::Node,
    code: &str,
    out: &mut Vec<CodeLensInfo>,
) {
    let kind = node.kind();
    let is_symbol = matches!(kind,
        "function_item" | "struct_item" | "enum_item" | "trait_item" |
        "impl_item" | "const_item" | "type_item"
    );

    if is_symbol {
        let name = extract_name(node, code).unwrap_or_else(|| kind.to_string());
        let ref_count = count_references(name, code);
        out.push(CodeLensInfo {
            symbol: name,
            kind: kind.to_string(),
            line: node.start_position().row + 1,
            reference_count: ref_count,
        });
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_code_lens(&child, code, out);
    }
}

fn collect_semantic_tokens(
    node: &tree_sitter::Node,
    code: &str,
    out: &mut Vec<SemanticToken>,
    depth: usize,
) {
    if depth > 100 { return; } // 防爆栈

    let kind = node.kind();
    let token_type = classify_token(kind);

    if token_type != "other" && node.child_count() == 0 {
        if let Ok(text) = node.utf8_text(code.as_bytes()) {
            if !text.trim().is_empty() {
                out.push(SemanticToken {
                    token: text.to_string(),
                    kind: token_type.to_string(),
                    line: node.start_position().row + 1,
                    col: node.start_position().column + 1,
                });
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_semantic_tokens(&child, code, out, depth + 1);
    }
}

fn collect_symbols(
    node: &tree_sitter::Node,
    code: &str,
    out: &mut Vec<ResolvedSymbol>,
) {
    let kind = node.kind();
    let visibility = extract_visibility(node, code);

    match kind {
        "function_item" | "struct_item" | "enum_item" | "trait_item" |
        "const_item" | "type_item" => {
            let name = extract_name(node, code).unwrap_or_else(|| kind.to_string());
            let sig = extract_signature(node, code, kind);
            out.push(ResolvedSymbol {
                name,
                kind: kind.to_string(),
                line: node.start_position().row + 1,
                col: node.start_position().column + 1,
                visibility: visibility.to_string(),
                signature: sig,
            });
        }
        "let_declaration" => {
            let name = extract_name(node, code).unwrap_or_default();
            if !name.is_empty() {
                out.push(ResolvedSymbol {
                    name,
                    kind: "variable".to_string(),
                    line: node.start_position().row + 1,
                    col: node.start_position().column + 1,
                    visibility: "private".to_string(),
                    signature: String::new(),
                });
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_symbols(&child, code, out);
    }
}

// ═══════════════════════════════════════════════════════════
// 纯函数 helper
// ═══════════════════════════════════════════════════════════

fn extract_name(node: &tree_sitter::Node, code: &str) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "name" || child.kind() == "identifier" || child.kind() == "type_identifier" {
            return child.utf8_text(code.as_bytes()).ok().map(|s| s.to_string());
        }
    }
    None
}

fn extract_visibility(node: &tree_sitter::Node, code: &str) -> &'static str {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "visibility_modifier" {
            if let Ok(text) = child.utf8_text(code.as_bytes()) {
                return if text.contains("pub") { "pub" } else { "private" };
            }
        }
    }
    "private"
}

fn extract_signature(node: &tree_sitter::Node, code: &str, kind: &str) -> String {
    if let Ok(text) = node.utf8_text(code.as_bytes()) {
        let sig = text.lines().next().unwrap_or(text);
        sig.trim().to_string()
    } else {
        kind.to_string()
    }
}

fn count_references(name: &str, code: &str) -> usize {
    let pattern = regex::Regex::new(&format!(r"\b{}\b", regex::escape(name))).unwrap();
    pattern.find_iter(code).count().saturating_sub(1) // subtract the definition
}

fn classify_token(kind: &str) -> &'static str {
    match kind {
        "fn" | "function_item" | "function" => "function",
        "struct" | "enum" | "trait" | "impl" | "type" => "type",
        "let" | "const" | "static" => "variable",
        "if" | "else" | "match" | "for" | "while" | "loop" | "return" | "break" | "continue" => "keyword",
        "pub" | "crate" | "mod" | "use" | "as" | "in" | "where" | "impl" | "dyn" => "keyword",
        "string_literal" | "raw_string_literal" => "string",
        "line_comment" | "block_comment" => "comment",
        "integer_literal" | "float_literal" => "number",
        "boolean_literal" => "boolean",
        "+" | "-" | "*" | "/" | "%" | "=" | "!" | "<" | ">" | "&" | "|" => "operator",
        "(" | ")" | "{" | "}" | "[" | "]" | ";" | "," | "." | ":" | "::" | "->" | "=>" => "punctuation",
        _ => "identifier",
    }
}

fn tree_ast_to_json(node: &tree_sitter::Node, code: &str, depth: usize) -> serde_json::Value {
    if depth > 20 { return serde_json::Value::String("...".into()); }

    let mut obj = serde_json::Map::new();
    obj.insert("kind".into(), node.kind().into());
    obj.insert("line".into(), (node.start_position().row + 1).into());
    obj.insert("col".into(), (node.start_position().column + 1).into());

    if node.child_count() == 0 {
        if let Ok(text) = node.utf8_text(code.as_bytes()) {
            obj.insert("text".into(), text.into());
        }
    } else {
        let mut children = Vec::new();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            children.push(tree_ast_to_json(&child, code, depth + 1));
        }
        obj.insert("children".into(), children.into());
    }

    serde_json::Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_code_lens_rust() {
        let h = JoyCodeHandler::new(".");
        // 测试 project 内 src/lib.rs
        let result = h.code_lens("src/lib.rs");
        if let Ok(lenses) = result {
            assert!(!lenses.is_empty(), "Should find at least some symbols");
            println!("CodeLens count: {}", lenses.len());
            for lens in lenses.iter().take(5) {
                println!("  {} @ {} (refs: {})", lens.symbol, lens.line, lens.reference_count);
            }
        }
    }

    #[test]
    fn test_semantic_tokens() {
        let h = JoyCodeHandler::new(".");
        let result = h.semantic_tokens("src/lib.rs");
        if let Ok(tokens) = result {
            assert!(!tokens.is_empty());
            println!("Semantic tokens: {}", tokens.len());
            let kind_counts: Vec<(&str, usize)> = {
                let mut kinds: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
                for t in &tokens {
                    *kinds.entry(&t.kind).or_default() += 1;
                }
                let mut v: Vec<_> = kinds.into_iter().collect();
                v.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
                v
            };
            for (kind, count) in kind_counts.iter().take(5) {
                println!("  {}: {}", kind, count);
            }
        }
    }

    #[test]
    fn test_resolve_symbols() {
        let h = JoyCodeHandler::new(".");
        let result = h.resolve_symbols("src/lib.rs");
        if let Ok(symbols) = result {
            println!("Symbols: {}", symbols.len());
            for sym in symbols.iter().take(3) {
                println!("  {} {} @ {}:{} ({})", sym.visibility, sym.kind, sym.line, sym.col, sym.signature);
            }
        }
    }
}
