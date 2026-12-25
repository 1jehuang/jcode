//! Lightweight repository structural map with an incremental on-disk symbol
//! index. Line-based extraction keeps it dependency-free and fast; precise
//! semantic queries belong to the LSP tool.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const REPO_MAP_CACHE_VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 1_048_576;
const MAX_SCANNED_FILES: usize = 20_000;
const MAX_SYMBOLS_PER_FILE: usize = 160;

const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    "out",
    "coverage",
    "Pods",
    "bower_components",
    "__pycache__",
    "venv",
];
const SKIP_HIDDEN_DIRS: &[&str] = &[".git", ".hg", ".svn", ".venv", ".next", ".nuxt", ".cache", ".turbo", ".idea", ".vscode", ".gradle"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Language {
    Rust,
    Python,
    JavaScript,
    Go,
    C,
    Java,
    Kotlin,
    Ruby,
    Php,
    Swift,
    Lua,
    Shell,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Symbol {
    pub name: String,
    pub kind: String,
    pub line: u32,
    pub depth: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct FileEntry {
    pub path: String,
    pub mtime_ns: u64,
    pub size: u64,
    pub lines: u32,
    pub symbols: Vec<Symbol>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RepoMapIndex {
    version: u32,
    root: String,
    files: Vec<FileEntry>,
}

pub(crate) fn language_for_path(path: &Path) -> Option<Language> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())?
        .to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => Language::Rust,
        "py" | "pyi" => Language::Python,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Language::JavaScript,
        "go" => Language::Go,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Language::C,
        "java" => Language::Java,
        "kt" | "kts" => Language::Kotlin,
        "rb" => Language::Ruby,
        "php" => Language::Php,
        "swift" => Language::Swift,
        "lua" => Language::Lua,
        "sh" | "bash" | "zsh" => Language::Shell,
        _ => return None,
    })
}

fn push_symbol(out: &mut Vec<Symbol>, kind: &str, name: &str, line: u32, depth: u8) {
    let name = name.trim().trim_matches(';').trim();
    if name.is_empty() || name.chars().count() > 80 {
        return;
    }
    if out.len() >= MAX_SYMBOLS_PER_FILE {
        return;
    }
    if out
        .last()
        .is_some_and(|last| last.line == line && last.name == name && last.kind == kind)
    {
        return;
    }
    out.push(Symbol {
        name: name.to_string(),
        kind: kind.to_string(),
        line,
        depth,
    });
}

fn leading_indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn depth_from_indent(line: &str, width: usize) -> u8 {
    (leading_indent(line) / width.max(1)).min(6) as u8
}

fn identifier_after(rest: &str) -> &str {
    let rest = rest.trim_start();
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(rest.len());
    &rest[..end]
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

fn strip_rust_modifiers(mut s: &str) -> &str {
    loop {
        let before = s;
        if let Some(rest) = s.strip_prefix("pub") {
            let trimmed = rest.trim_start();
            if trimmed.len() != rest.len() || rest.starts_with('(') {
                s = trimmed;
                if s.starts_with('(')
                    && let Some(end) = s.find(')')
                {
                    s = s[end + 1..].trim_start();
                }
            }
        }
        for keyword in ["async", "unsafe", "default"] {
            if let Some(rest) = s.strip_prefix(keyword) {
                if rest.starts_with(char::is_whitespace) {
                    s = rest.trim_start();
                }
            }
        }
        if let Some(rest) = s.strip_prefix("const") {
            if rest.starts_with(char::is_whitespace) {
                let after = rest.trim_start();
                if after.starts_with("fn ")
                    || after.starts_with("unsafe ")
                    || after.starts_with("extern ")
                    || after.starts_with("async ")
                {
                    s = after;
                }
            }
        }
        if let Some(rest) = s.strip_prefix("extern") {
            let trimmed = rest.trim_start();
            if trimmed.len() != rest.len() {
                if let Some(after_quote) = trimmed.strip_prefix('"')
                    && let Some(end) = after_quote.find('"')
                {
                    s = after_quote[end + 1..].trim_start();
                } else if !trimmed.starts_with('"') {
                    s = trimmed;
                }
            }
        }
        if s == before {
            break;
        }
    }
    s
}

fn skip_leading_generics(mut s: &str) -> &str {
    s = s.trim_start();
    if !s.starts_with('<') {
        return s;
    }
    let mut depth = 0usize;
    for (index, c) in s.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return s[index + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    ""
}

fn extract_rust(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with("#[")
            || trimmed.starts_with("#![")
        {
            continue;
        }
        let depth = depth_from_indent(line, 4);
        let rest = strip_rust_modifiers(trimmed);
        if rest.is_empty() {
            continue;
        }
        if let Some(after) = rest.strip_prefix("fn ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "fn", name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("struct ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "struct", name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("enum ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "enum", name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("union ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "union", name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("trait ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "trait", name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("mod ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "mod", name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("type ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "type", name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("static ")
            .or_else(|| rest.strip_prefix("const "))
        {
            let kind = if rest.starts_with("static ") { "static" } else { "const" };
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, kind, name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("macro_rules!") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "macro", name, line_no, depth);
            }
        } else if rest == "impl" || rest.starts_with("impl ") || rest.starts_with("impl<") {
            let after = rest.trim_start_matches("impl").trim_start();
            let after = skip_leading_generics(after);
            let name = after.split('{').next().unwrap_or("").trim();
            if !name.is_empty() {
                push_symbol(
                    &mut out,
                    "impl",
                    &name.chars().take(70).collect::<String>(),
                    line_no,
                    depth,
                );
            }
        }
    }
    out
}

fn extract_python(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    let mut doc_delim: Option<&str> = None;
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if let Some(delim) = doc_delim {
            if line.matches(delim).count() % 2 == 1 {
                doc_delim = None;
            }
            continue;
        }
        if trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
            let delim = if trimmed.starts_with("\"\"\"") { "\"\"\"" } else { "'''" };
            if line.matches(delim).count() % 2 == 1 {
                doc_delim = Some(delim);
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('@') {
            continue;
        }
        let depth = depth_from_indent(line, 4);
        let rest = trimmed.strip_prefix("async ").map(str::trim_start).unwrap_or(trimmed);
        if let Some(after) = rest.strip_prefix("class ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "class", name, line_no, depth);
            }
        } else if let Some(after) = rest.strip_prefix("def ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                push_symbol(&mut out, "def", name, line_no, depth);
            }
        }
    }
    out
}

fn strip_js_modifiers(mut s: &str) -> &str {
    loop {
        let before = s;
        for keyword in ["export", "default", "declare", "abstract"] {
            if let Some(rest) = s.strip_prefix(keyword) {
                if rest.starts_with(char::is_whitespace) {
                    s = rest.trim_start();
                }
            }
        }
        if s == before {
            break;
        }
    }
    s
}

const JS_CONTROL_WORDS: &[&str] = &[
    "if", "for", "while", "switch", "catch", "else", "do", "try", "finally", "with", "return",
    "function", "class", "interface", "type", "enum", "namespace", "module", "await", "new",
];

fn extract_javascript(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with('}')
        {
            continue;
        }
        let depth = depth_from_indent(line, 2);
        let rest = strip_js_modifiers(trimmed);
        for keyword in ["function", "class", "interface", "type", "enum", "namespace", "module"] {
            if let Some(after) = rest.strip_prefix(keyword) {
                if after.starts_with(char::is_whitespace) || after.starts_with('*') {
                    let after = after.trim_start_matches('*').trim_start();
                    let name = identifier_after(after);
                    if is_identifier(name) || keyword == "function" && name.is_empty() {
                        let kind = if keyword == "function" { "function" } else { keyword };
                        if is_identifier(name) {
                            push_symbol(&mut out, kind, name, line_no, depth);
                        }
                    }
                    continue;
                }
            }
        }
        let rest_async = rest.strip_prefix("async ").map(str::trim_start).unwrap_or(rest);
        if let Some(after) = rest_async.strip_prefix("function") {
            if after.starts_with(char::is_whitespace) || after.starts_with('*') {
                let name = identifier_after(after.trim_start_matches('*'));
                if is_identifier(name) {
                    push_symbol(&mut out, "function", name, line_no, depth);
                }
                continue;
            }
        }
        if let Some(after) = rest
            .strip_prefix("const ")
            .or_else(|| rest.strip_prefix("let "))
            .or_else(|| rest.strip_prefix("var "))
        {
            let name = identifier_after(after);
            let after_name = after.trim_start();
            let after_name = &after_name[name.len()..];
            if let Some(eq) = after_name.find('=') {
                let value = &after_name[eq + 1..];
                if value.contains("=>") || value.contains("function") {
                    if is_identifier(name) {
                        push_symbol(&mut out, "function", name, line_no, depth);
                    }
                }
            }
            continue;
        }
        // Class/object methods: `name(args) {`, `static async name(args) {`.
        if trimmed.ends_with('{') && trimmed.contains('(') {
            let candidate = rest_async
                .strip_prefix("static ")
                .map(str::trim_start)
                .unwrap_or(rest_async);
            let Some((prefix, _)) = candidate.split_once('(') else {
                continue;
            };
            let prefix = prefix.trim();
            if prefix.is_empty()
                || prefix.contains('=')
                || prefix.contains('.')
                || prefix.contains('[')
                || prefix.contains(')')
            {
                continue;
            }
            let name = prefix.split_whitespace().last().unwrap_or("");
            if JS_CONTROL_WORDS.contains(&name) || !is_identifier(name) {
                continue;
            }
            // Require the closing paren on the same line for simple methods.
            if !trimmed.contains(')') {
                continue;
            }
            push_symbol(&mut out, "method", name, line_no, depth + 1);
        }
    }
    out
}

fn extract_go(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("/*") {
            continue;
        }
        let depth = depth_from_indent(line, 4);
        if let Some(after) = trimmed.strip_prefix("func ") {
            let after = after.trim_start();
            let name = if after.starts_with('(') {
                let receiver = after
                    .find(')')
                    .map(|end| after[end + 1..].trim_start())
                    .unwrap_or("");
                identifier_after(receiver)
            } else {
                identifier_after(after)
            };
            if is_identifier(name) {
                push_symbol(&mut out, "func", name, line_no, depth);
            }
        } else if let Some(after) = trimmed.strip_prefix("type ") {
            let name = identifier_after(after);
            if is_identifier(name) {
                let tail = after.trim_start();
                let tail = tail[name.len()..].trim_start();
                let kind = if tail.starts_with("struct") {
                    "struct"
                } else if tail.starts_with("interface") {
                    "interface"
                } else {
                    "type"
                };
                push_symbol(&mut out, kind, name, line_no, depth);
            }
        }
    }
    out
}

const C_CONTROL_WORDS: &[&str] = &[
    "if", "for", "while", "switch", "catch", "else", "do", "return", "sizeof", "alignof",
];

fn extract_c(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with('#')
            || trimmed.starts_with("template")
        {
            continue;
        }
        let depth = depth_from_indent(line, 4);
        for keyword in ["class", "struct", "namespace", "union"] {
            if let Some(after) = trimmed.strip_prefix(keyword) {
                if after.starts_with(char::is_whitespace) {
                    let name = identifier_after(after);
                    if is_identifier(name) {
                        push_symbol(&mut out, keyword, name, line_no, depth);
                    }
                }
            }
        }
        if let Some(after) = trimmed.strip_prefix("enum") {
            if after.starts_with(char::is_whitespace) {
                let after = after.trim_start();
                let after = after
                    .strip_prefix("class ")
                    .or_else(|| after.strip_prefix("struct "))
                    .unwrap_or(after);
                let name = identifier_after(after);
                if is_identifier(name) {
                    push_symbol(&mut out, "enum", name, line_no, depth);
                }
            }
        }
        if let Some(after) = trimmed.strip_prefix("using ") {
            let name = identifier_after(after);
            let tail = after.trim_start();
            if is_identifier(name) && tail[name.len()..].trim_start().starts_with('=') {
                push_symbol(&mut out, "type", name, line_no, depth);
            }
        }
        // Top-level-ish function definitions: `int foo(int x) {`
        if trimmed.ends_with('{') && trimmed.contains('(') && trimmed.contains(')') {
            let Some((prefix, _)) = trimmed.split_once('(') else {
                continue;
            };
            if prefix.contains('=') || prefix.starts_with("return ") {
                continue;
            }
            let token = prefix
                .split_whitespace()
                .last()
                .unwrap_or("")
                .trim_start_matches(['*', '&']);
            let token = token.rsplit("::").next().unwrap_or(token);
            if token.is_empty()
                || C_CONTROL_WORDS.contains(&token)
                || token.contains(')')
                || token.starts_with(['.', '['])
            {
                continue;
            }
            let token = prefix.split_whitespace().last().unwrap_or("").trim_start_matches(['*', '&']);
            if token.is_empty() || C_CONTROL_WORDS.contains(&token) {
                continue;
            }
            let display_name = if token.contains("::") { token } else { token.rsplit("::").next().unwrap_or(token) };
            if display_name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == ':' || c == '~') {
                // Skip macro-looking calls with no obvious return type.
                if prefix.split_whitespace().count() >= 2 || token.contains("::") {
                    push_symbol(&mut out, "fn", display_name, line_no, depth);
                }
            }
        }
    }
    out
}

const JAVA_MODIFIERS: &[&str] = &[
    "public", "private", "protected", "static", "final", "abstract", "synchronized", "native",
    "default", "strictfp", "sealed", "non",
];

fn strip_modifiers<'a>(mut s: &'a str, modifiers: &[&str]) -> &'a str {
    loop {
        let before = s;
        for modifier in modifiers {
            if let Some(rest) = s.strip_prefix(modifier) {
                if rest.starts_with(char::is_whitespace) {
                    s = rest.trim_start();
                }
            }
        }
        if s == before {
            break;
        }
    }
    s
}

fn extract_java(text: &str, kotlin: bool) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with('@')
        {
            continue;
        }
        let depth = depth_from_indent(line, 4);
        let rest = if kotlin {
            strip_modifiers(trimmed, &["public", "private", "protected", "internal", "open", "final", "abstract", "override", "suspend", "inline", "operator", "infix", "data", "sealed", "enum", "companion"])
        } else {
            strip_modifiers(trimmed, JAVA_MODIFIERS)
        };
        for keyword in ["class", "interface", "enum", "record", "object"] {
            if let Some(after) = rest.strip_prefix(keyword) {
                if after.starts_with(char::is_whitespace) || (kotlin && keyword == "object") {
                    let name = identifier_after(after);
                    if is_identifier(name) {
                        push_symbol(&mut out, keyword, name, line_no, depth);
                    }
                }
            }
        }
        if kotlin {
            if let Some(after) = rest.strip_prefix("fun ") {
                let name = identifier_after(after.strip_prefix("<").map(|_| after).unwrap_or(after));
                if is_identifier(name) {
                    push_symbol(&mut out, "fun", name, line_no, depth);
                }
            }
        } else if trimmed.contains('(') && trimmed.contains(')') && (trimmed.ends_with('{') || trimmed.ends_with(';')) {
            if trimmed.ends_with('{') {
                let Some((prefix, _)) = rest.split_once('(') else {
                    continue;
                };
                let token = prefix.split_whitespace().last().unwrap_or("");
                if !token.is_empty()
                    && is_identifier(token)
                    && !C_CONTROL_WORDS.contains(&token)
                    && prefix.split_whitespace().count() >= 1
                    && !prefix.contains('=')
                    && !prefix.contains('.')
                {
                    push_symbol(&mut out, "fn", token, line_no, depth);
                }
            }
        }
    }
    out
}

fn extract_ruby(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let depth = depth_from_indent(line, 2);
        for keyword in ["def", "class", "module"] {
            if let Some(after) = trimmed.strip_prefix(keyword) {
                if after.starts_with(char::is_whitespace) {
                    let raw = after.trim_start();
                    let raw = raw.split('(').next().unwrap_or(raw).trim();
                    let raw = raw.split_whitespace().next().unwrap_or(raw);
                    let name = raw.trim_end_matches(';');
                    if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '?' | '!' | '.' | ':' | '=')) {
                        push_symbol(&mut out, if keyword == "def" { "def" } else { keyword }, name, line_no, depth);
                    }
                }
            }
        }
    }
    out
}

fn extract_php(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with("/*") {
            continue;
        }
        let depth = depth_from_indent(line, 4);
        let rest = strip_modifiers(trimmed, &["public", "private", "protected", "static", "abstract", "final", "readonly"]);
        for keyword in ["class", "interface", "trait", "enum", "function"] {
            if let Some(after) = rest.strip_prefix(keyword) {
                if after.starts_with(char::is_whitespace) {
                    let name = identifier_after(after);
                    if is_identifier(name) {
                        push_symbol(&mut out, if keyword == "function" { "fn" } else { keyword }, name, line_no, depth);
                    }
                }
            }
        }
    }
    out
}

fn extract_swift(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("/*") {
            continue;
        }
        let depth = depth_from_indent(line, 4);
        let rest = strip_modifiers(trimmed, &["public", "private", "fileprivate", "internal", "open", "static", "final", "override", "mutating", "unowned", "weak", "lazy"]);
        for keyword in ["func", "class", "struct", "enum", "protocol", "extension"] {
            if let Some(after) = rest.strip_prefix(keyword) {
                if after.starts_with(char::is_whitespace) {
                    let name = identifier_after(after);
                    if is_identifier(name) {
                        push_symbol(&mut out, if keyword == "func" { "fn" } else { keyword }, name, line_no, depth);
                    }
                }
            }
        }
    }
    out
}

fn extract_lua(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }
        let depth = depth_from_indent(line, 2);
        if let Some(after) = trimmed.strip_prefix("local function ").or_else(|| trimmed.strip_prefix("function ")) {
            let name = after.split('(').next().unwrap_or("").trim();
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':')) {
                push_symbol(&mut out, "fn", name, line_no, depth);
            }
        } else if let Some((name, _)) = trimmed.split_once("= function") {
            let name = name.trim();
            if is_identifier(name) {
                push_symbol(&mut out, "fn", name, line_no, depth);
            }
        }
    }
    out
}

fn extract_shell(text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let depth = depth_from_indent(line, 2);
        if let Some(after) = trimmed.strip_prefix("function ") {
            let name = after.split(['(', ' ', '{']).next().unwrap_or("").trim();
            if is_identifier(name) {
                push_symbol(&mut out, "fn", name, line_no, depth);
            }
        } else if trimmed.contains("()") {
            let name = trimmed.split('(').next().unwrap_or("").trim();
            if is_identifier(name) && trimmed.ends_with('{') {
                push_symbol(&mut out, "fn", name, line_no, depth);
            }
        }
    }
    out
}

pub(crate) fn extract_symbols(language: Language, text: &str) -> Vec<Symbol> {
    match language {
        Language::Rust => extract_rust(text),
        Language::Python => extract_python(text),
        Language::JavaScript => extract_javascript(text),
        Language::Go => extract_go(text),
        Language::C => extract_c(text),
        Language::Java => extract_java(text, false),
        Language::Kotlin => extract_java(text, true),
        Language::Ruby => extract_ruby(text),
        Language::Php => extract_php(text),
        Language::Swift => extract_swift(text),
        Language::Lua => extract_lua(text),
        Language::Shell => extract_shell(text),
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub(crate) fn cache_path_for_root(root: &Path) -> Option<PathBuf> {
    let config_dir = crate::storage::app_config_dir().ok()?;
    let hash = fnv1a(root.to_string_lossy().as_bytes());
    Some(
        config_dir
            .join("cache")
            .join("repo_map")
            .join(format!("{hash:016x}.json")),
    )
}

fn collect_repo_files(root: &Path) -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            if files.len() >= MAX_SCANNED_FILES {
                return files;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry.path();
            if file_type.is_dir() {
                if file_type.is_symlink()
                    || name.starts_with('.')
                    || SKIP_DIRS.contains(&name.as_ref())
                    || SKIP_HIDDEN_DIRS.contains(&name.as_ref())
                {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                if name.starts_with('.') {
                    continue;
                }
                if language_for_path(&path).is_none() {
                    continue;
                }
                if let Ok(meta) = entry.metadata()
                    && meta.len() > MAX_FILE_BYTES
                {
                    continue;
                }
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((rel, path));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn mtime_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

fn write_cache(path: &Path, index: &RepoMapIndex) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(index)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub(crate) fn build_index(root: &Path, refresh: bool) -> Result<RepoMapIndex> {
    let root = std::fs::canonicalize(root)
        .with_context(|| format!("cannot resolve repository root {}", root.display()))?;
    // Unit tests must not touch the user's real cache directory; explicit
    // cache paths are exercised through build_index_with_cache.
    let cache_path = if cfg!(test) {
        None
    } else {
        cache_path_for_root(&root)
    };
    build_index_with_cache(&root, cache_path.as_deref(), refresh)
}

pub(crate) fn build_index_with_cache(
    root: &Path,
    cache_path: Option<&Path>,
    refresh: bool,
) -> Result<RepoMapIndex> {
    let root = std::fs::canonicalize(root)
        .with_context(|| format!("cannot resolve repository root {}", root.display()))?;
    let root_str = root.to_string_lossy().into_owned();
    let mut cached: HashMap<String, FileEntry> = HashMap::new();
    if !refresh
        && let Some(cache_path) = cache_path
        && let Ok(bytes) = std::fs::read(cache_path)
        && let Ok(index) = serde_json::from_slice::<RepoMapIndex>(&bytes)
        && index.version == REPO_MAP_CACHE_VERSION
        && index.root == root_str
    {
        cached = index
            .files
            .into_iter()
            .map(|entry| (entry.path.clone(), entry))
            .collect();
    }
    let scanned = collect_repo_files(&root);
    let mut entries = Vec::with_capacity(scanned.len());
    let mut changed = refresh || cached.is_empty();
    for (rel, abs) in scanned {
        let Ok(meta) = std::fs::metadata(&abs) else {
            continue;
        };
        let mtime = mtime_ns(&meta);
        let size = meta.len();
        if let Some(entry) = cached.get(&rel)
            && entry.mtime_ns == mtime
            && entry.size == size
        {
            entries.push(entry.clone());
            continue;
        }
        let Some(language) = language_for_path(Path::new(&rel)) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&abs) else {
            continue;
        };
        if bytes.len() as u64 > MAX_FILE_BYTES || bytes.iter().take(4096).any(|byte| *byte == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let symbols = extract_symbols(language, &text);
        let lines = text.lines().count() as u32;
        entries.push(FileEntry {
            path: rel,
            mtime_ns: mtime,
            size,
            lines,
            symbols,
        });
        changed = true;
    }
    if entries.len() != cached.len() {
        changed = true;
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let index = RepoMapIndex {
        version: REPO_MAP_CACHE_VERSION,
        root: root_str,
        files: entries,
    };
    if changed
        && let Some(cache_path) = cache_path
        && let Err(error) = write_cache(cache_path, &index)
    {
        crate::logging::warn(&format!(
            "[repo_map] failed to write cache {}: {}",
            cache_path.display(),
            error
        ));
    }
    Ok(index)
}

fn normalize_scope(scope: Option<&str>) -> Option<String> {
    let scope = scope.unwrap_or("").trim().replace('\\', "/");
    let scope = scope.trim_start_matches("./").trim_matches('/');
    if scope.is_empty() || scope == "." {
        None
    } else {
        Some(scope.to_string())
    }
}

fn path_in_scope(path: &str, scope: &Option<String>) -> bool {
    match scope {
        None => true,
        Some(prefix) => path == prefix || path.starts_with(&format!("{prefix}/")),
    }
}

pub(crate) fn render_repo_map(
    index: &RepoMapIndex,
    scope: Option<&str>,
    query: Option<&str>,
    max_files: usize,
    max_chars: usize,
) -> String {
    let scope = normalize_scope(scope);
    let query = query
        .map(|query| query.trim().to_lowercase())
        .filter(|query| !query.is_empty());
    let limit_files = max_files.max(1);
    let limit_chars = max_chars.max(400);
    let scoped: Vec<&FileEntry> = index
        .files
        .iter()
        .filter(|file| path_in_scope(&file.path, &scope))
        .collect();
    let total_files = scoped.len();
    let total_symbols: usize = scoped.iter().map(|file| file.symbols.len()).sum();

    let mut matching_symbols: HashMap<&str, Vec<&Symbol>> = HashMap::new();
    let mut files: Vec<&FileEntry> = scoped
        .into_iter()
        .filter(|file| {
            let Some(query) = &query else {
                return true;
            };
            let path_match = file.path.to_lowercase().contains(query);
            let matched: Vec<&Symbol> = file
                .symbols
                .iter()
                .filter(|symbol| symbol.name.to_lowercase().contains(query))
                .collect();
            if path_match || !matched.is_empty() {
                matching_symbols.insert(file.path.as_str(), matched);
                true
            } else {
                false
            }
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let mut header = format!("Repo map: {} ({} files; {} symbols", index.root, total_files, total_symbols);
    if let Some(scope) = &scope {
        header.push_str(&format!("; scope {scope}"));
    }
    if let Some(query) = &query {
        header.push_str(&format!("; query {query:?}"));
    }
    header.push(')');
    let mut out = String::new();
    out.push_str(&header);
    out.push('\n');

    if files.is_empty() {
        out.push_str("No files matched.\n");
        return out;
    }

    let mut included_files = 0usize;
    let mut omitted_files = 0usize;
    for file in files {
        if included_files >= limit_files {
            omitted_files += 1;
            continue;
        }
        let path_matches_query = query
            .as_ref()
            .map(|query| file.path.to_lowercase().contains(query))
            .unwrap_or(true);
        let symbols: Vec<&Symbol> = if query.is_none() || path_matches_query {
            file.symbols.iter().collect()
        } else {
            matching_symbols
                .get(file.path.as_str())
                .cloned()
                .unwrap_or_default()
        };
        let remaining = limit_chars.saturating_sub(out.chars().count());
        let mut block = format!("{} ({} lines)\n", file.path, file.lines);
        if block.chars().count() + 80 > remaining {
            omitted_files += 1;
            continue;
        }
        let mut shown = 0usize;
        for symbol in &symbols {
            if shown >= 80 {
                break;
            }
            let indent = "  ".repeat(symbol.depth as usize + 1);
            let line = format!("{indent}{} {} L{}\n", symbol.kind, symbol.name, symbol.line);
            if out.chars().count() + block.chars().count() + line.chars().count() > limit_chars {
                break;
            }
            block.push_str(&line);
            shown += 1;
        }
        if shown < symbols.len() {
            let more = format!("  … and {} more symbols\n", symbols.len() - shown);
            if out.chars().count() + block.chars().count() + more.chars().count() <= limit_chars {
                block.push_str(&more);
            }
        }
        out.push_str(&block);
        included_files += 1;
    }
    if omitted_files > 0 {
        out.push_str(&format!(
            "… and {} more files omitted (raise max_files, narrow path, or add a query)\n",
            omitted_files
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_symbols_cover_visibility_impls_and_macros() {
        let text = r#"
pub async fn top_level<T>(x: T) -> T { x }
#[derive(Debug)]
pub(crate) struct Widget { id: u32 }
pub enum Mode { Plan, Build }
pub trait Handler { fn handle(&self); }
impl<T: Clone> Handler for Widget<T> {
    pub fn handle(&self) {}
    async unsafe fn inner(&self) {}
}
mod nested;
pub const LIMIT: usize = 4;
macro_rules! helper { () => {} }
"#;
        let symbols = extract_symbols(Language::Rust, text);
        let pairs: Vec<(&str, &str)> = symbols
            .iter()
            .map(|symbol| (symbol.kind.as_str(), symbol.name.as_str()))
            .collect();
        assert!(pairs.contains(&("fn", "top_level")), "{pairs:?}");
        assert!(pairs.contains(&("struct", "Widget")), "{pairs:?}");
        assert!(pairs.contains(&("enum", "Mode")), "{pairs:?}");
        assert!(pairs.contains(&("trait", "Handler")), "{pairs:?}");
        assert!(pairs.contains(&("impl", "Handler for Widget<T>")), "{pairs:?}");
        assert!(pairs.contains(&("fn", "handle")), "{pairs:?}");
        assert!(pairs.contains(&("fn", "inner")), "{pairs:?}");
        assert!(pairs.contains(&("mod", "nested")), "{pairs:?}");
        assert!(pairs.contains(&("const", "LIMIT")), "{pairs:?}");
        assert!(pairs.contains(&("macro", "helper")), "{pairs:?}");
        let inner = symbols.iter().find(|symbol| symbol.name == "inner").unwrap();
        assert_eq!(inner.depth, 1);
    }

    #[test]
    fn python_typescript_go_and_c_symbols_are_extracted() {
        let python = "class Engine:\n    \"\"\"def fake()\"\"\"\n    async def run(self):\n        pass\ndef helper():\n    pass\n# def commented():\n";
        let py = extract_symbols(Language::Python, python);
        let py_pairs: Vec<(&str, &str)> = py
            .iter()
            .map(|symbol| (symbol.kind.as_str(), symbol.name.as_str()))
            .collect();
        assert!(py_pairs.contains(&("class", "Engine")), "{py_pairs:?}");
        assert!(py_pairs.contains(&("def", "run")), "{py_pairs:?}");
        assert!(py_pairs.contains(&("def", "helper")), "{py_pairs:?}");
        assert!(!py_pairs.contains(&("def", "fake")), "{py_pairs:?}");
        assert!(!py_pairs.contains(&("def", "commented")), "{py_pairs:?}");

        let ts = r#"
export interface Options { name: string }
export const make = (options: Options) => {
  return options;
};
export class Service {
  async start(client: Client): Promise<void> {
    if (client.ready) {
      return;
    }
  }
}
export default function boot() {}
"#;
        let js = extract_symbols(Language::JavaScript, ts);
        let js_pairs: Vec<(&str, &str)> = js
            .iter()
            .map(|symbol| (symbol.kind.as_str(), symbol.name.as_str()))
            .collect();
        assert!(js_pairs.contains(&("interface", "Options")), "{js_pairs:?}");
        assert!(js_pairs.contains(&("function", "make")), "{js_pairs:?}");
        assert!(js_pairs.contains(&("class", "Service")), "{js_pairs:?}");
        assert!(js_pairs.contains(&("method", "start")), "{js_pairs:?}");
        assert!(js_pairs.contains(&("function", "boot")), "{js_pairs:?}");
        assert!(!js_pairs.contains(&("method", "if")), "{js_pairs:?}");

        let go = "package main\ntype Server struct {\n}\ntype Store interface {\n}\nfunc (s *Server) Run() {\n}\nfunc main() {\n}\n";
        let go_symbols = extract_symbols(Language::Go, go);
        let go_pairs: Vec<(&str, &str)> = go_symbols
            .iter()
            .map(|symbol| (symbol.kind.as_str(), symbol.name.as_str()))
            .collect();
        assert!(go_pairs.contains(&("struct", "Server")), "{go_pairs:?}");
        assert!(go_pairs.contains(&("interface", "Store")), "{go_pairs:?}");
        assert!(go_pairs.contains(&("func", "Run")), "{go_pairs:?}");
        assert!(go_pairs.contains(&("func", "main")), "{go_pairs:?}");

        let c = "namespace app {\nclass Widget {\n};\nstruct Point {\n};\nenum class Color { Red };\nint compute(int x) {\n  if (x) { return 1; }\n  return 0;\n}\n";
        let c_symbols = extract_symbols(Language::C, c);
        let c_pairs: Vec<(&str, &str)> = c_symbols
            .iter()
            .map(|symbol| (symbol.kind.as_str(), symbol.name.as_str()))
            .collect();
        assert!(c_pairs.contains(&("namespace", "app")), "{c_pairs:?}");
        assert!(c_pairs.contains(&("class", "Widget")), "{c_pairs:?}");
        assert!(c_pairs.contains(&("struct", "Point")), "{c_pairs:?}");
        assert!(c_pairs.contains(&("enum", "Color")), "{c_pairs:?}");
        assert!(c_pairs.contains(&("fn", "compute")), "{c_pairs:?}");
        assert!(!c_pairs.contains(&("fn", "if")), "{c_pairs:?}");
    }

    fn make_repo() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("src/node_modules/pkg")).unwrap();
        std::fs::create_dir_all(root.join("src/target/debug")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            "pub fn alpha() {}\nstruct Beta;\n",
        )
        .unwrap();
        std::fs::write(root.join("src/app.py"), "class Gamma:\n    def delta(self):\n        pass\n").unwrap();
        std::fs::write(root.join("src/node_modules/pkg/index.js"), "function ignored() {}\n").unwrap();
        std::fs::write(root.join("src/target/debug/gen.rs"), "fn ignored() {}\n").unwrap();
        std::fs::write(root.join(".hidden/secret.rs"), "fn hidden() {}\n").unwrap();
        std::fs::write(root.join("README.md"), "# not code\n").unwrap();
        temp
    }

    #[test]
    fn build_index_skips_ignored_dirs_and_caches_incrementally() {
        let temp = make_repo();
        let root = temp.path();
        let cache = temp.path().join("cache/repo-map.json");
        let index = build_index_with_cache(root, Some(&cache), false).unwrap();
        let paths: Vec<&str> = index.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, vec!["src/app.py", "src/lib.rs"]);
        let lib = index
            .files
            .iter()
            .find(|file| file.path == "src/lib.rs")
            .unwrap();
        assert_eq!(lib.symbols.len(), 2);

        // Prove the second build reuses the cached entry: tamper with the
        // cached symbol and keep mtime/size unchanged.
        let mut cached: RepoMapIndex =
            serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        for file in &mut cached.files {
            if file.path == "src/lib.rs" {
                file.symbols[0].name = "from_cache".into();
            }
        }
        write_cache(&cache, &cached).unwrap();
        let reused = build_index_with_cache(root, Some(&cache), false).unwrap();
        let lib = reused
            .files
            .iter()
            .find(|file| file.path == "src/lib.rs")
            .unwrap();
        assert_eq!(lib.symbols[0].name, "from_cache");

        // Changing the file invalidates only that entry.
        std::fs::write(
            root.join("src/lib.rs"),
            "pub fn alpha() {}\npub fn epsilon() {}\nstruct Beta;\n",
        )
        .unwrap();
        let updated = build_index_with_cache(root, Some(&cache), false).unwrap();
        let lib = updated
            .files
            .iter()
            .find(|file| file.path == "src/lib.rs")
            .unwrap();
        assert!(lib.symbols.iter().any(|symbol| symbol.name == "epsilon"));
        assert!(!lib.symbols.iter().any(|symbol| symbol.name == "from_cache"));

        // refresh ignores cached symbols even when the mtime/size match.
        let mut cached: RepoMapIndex =
            serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        for file in &mut cached.files {
            if file.path == "src/lib.rs" {
                file.symbols.clear();
            }
        }
        write_cache(&cache, &cached).unwrap();
        let cached_build = build_index_with_cache(root, Some(&cache), false).unwrap();
        let lib = cached_build
            .files
            .iter()
            .find(|file| file.path == "src/lib.rs")
            .unwrap();
        assert!(lib.symbols.is_empty());
        let refreshed = build_index_with_cache(root, Some(&cache), true).unwrap();
        let lib = refreshed
            .files
            .iter()
            .find(|file| file.path == "src/lib.rs")
            .unwrap();
        assert!(lib.symbols.iter().any(|symbol| symbol.name == "alpha"));
    }

    #[test]
    fn render_filters_scope_query_and_budgets() {
        let temp = make_repo();
        let index = build_index_with_cache(temp.path(), None, true).unwrap();
        let all = render_repo_map(&index, None, None, 100, 12_000);
        assert!(all.contains("src/lib.rs (2 lines)"), "{all}");
        assert!(all.contains("  fn alpha L1"), "{all}");
        assert!(all.contains("  struct Beta L2"), "{all}");
        assert!(all.contains("src/app.py"), "{all}");
        assert!(!all.contains("node_modules"), "{all}");
        assert!(!all.contains("hidden"), "{all}");

        let scoped = render_repo_map(&index, Some("src/app.py"), None, 100, 12_000);
        assert!(scoped.contains("src/app.py"), "{scoped}");
        assert!(!scoped.contains("src/lib.rs"), "{scoped}");

        let queried = render_repo_map(&index, None, Some("beta"), 100, 12_000);
        assert!(queried.contains("src/lib.rs"), "{queried}");
        assert!(queried.contains("struct Beta"), "{queried}");
        assert!(!queried.contains("fn alpha"), "{queried}");
        assert!(!queried.contains("src/app.py"), "{queried}");

        let path_query = render_repo_map(&index, None, Some("app.py"), 100, 12_000);
        assert!(path_query.contains("src/app.py"), "{path_query}");
        assert!(path_query.contains("def delta"), "{path_query}");

        let none = render_repo_map(&index, None, Some("no-such-symbol"), 100, 12_000);
        assert!(none.contains("No files matched."), "{none}");

        let limited = render_repo_map(&index, None, None, 1, 12_000);
        assert!(limited.contains("more files omitted"), "{limited}");

        let tiny = render_repo_map(&index, None, None, 100, 400);
        assert!(tiny.chars().count() <= 500, "{}", tiny.chars().count());
    }
}
