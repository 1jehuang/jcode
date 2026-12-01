//! Purpose: opt-in leading-command grammar with typed positional arguments.
//! Invariants: Leading-command parsing is opt-in and never performs shell expansion.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/parse.rs
//! ├── crates/jcode-protocol/src/command/catalog.rs
//! ├── crates/jcode-protocol/src/command/contracts.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/command/parse.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! └── crates/jcode-protocol/src/command/tests.rs
use super::*;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsePolicy {
    Harmonized,
    LegacyLeading,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub command_id: CommandId,
    pub name_end: usize,
    pub arguments: BTreeMap<String, Vec<ArgumentValue>>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseResult {
    Prompt,
    Command(ParsedCommand),
    Rejected(ErrorCode),
}

pub fn parse_command(input: &str, catalog: &CommandCatalog, policy: ParsePolicy) -> ParseResult {
    // Leading whitespace is an explicit escape in the harmonized grammar.
    let text = match policy {
        ParsePolicy::Harmonized => input,
        ParsePolicy::LegacyLeading => input.trim_start(),
    };
    if text.len() > 65536 {
        return ParseResult::Rejected(ErrorCode::InvalidArguments);
    }
    if !text.starts_with('/') || text.starts_with("//") {
        return ParseResult::Prompt;
    }
    let Some((name, descriptor)) = catalog.longest_prefix(text) else {
        let token = text.split_whitespace().next().unwrap_or_default();
        return if token[1..].contains('/') || token.contains('.') || token.contains('\\') {
            ParseResult::Prompt
        } else {
            ParseResult::Rejected(ErrorCode::UnknownCommand)
        };
    };
    if policy == ParsePolicy::Harmonized
        && descriptor.compatibility != CompatibilityDisposition::Harmonized
    {
        return ParseResult::Rejected(ErrorCode::UnsupportedCapability);
    }
    let Some(tokens) = tokenize_arguments(&text[name.len()..]) else {
        return ParseResult::Rejected(ErrorCode::InvalidArguments);
    };
    let mut arguments = BTreeMap::new();
    let mut tokens = tokens.into_iter().peekable();
    for spec in &descriptor.arguments {
        let mut values = Vec::new();
        while let Some(token) = tokens.next() {
            let value = match &spec.kind {
                ArgumentKind::String => ArgumentValue::String(token),
                ArgumentKind::Path => ArgumentValue::Path(token),
                ArgumentKind::Integer => match token.parse() {
                    Ok(v) => ArgumentValue::Integer(v),
                    Err(_) => return ParseResult::Rejected(ErrorCode::InvalidArguments),
                },
                ArgumentKind::Boolean => match token.as_str() {
                    "true" => ArgumentValue::Boolean(true),
                    "false" => ArgumentValue::Boolean(false),
                    _ => return ParseResult::Rejected(ErrorCode::InvalidArguments),
                },
                ArgumentKind::Enum(allowed) => {
                    if allowed.contains(&token) {
                        ArgumentValue::Enum(token)
                    } else {
                        return ParseResult::Rejected(ErrorCode::InvalidArguments);
                    }
                }
            };
            values.push(value);
            if !spec.repeated {
                break;
            }
        }
        if spec.required && values.is_empty() {
            return ParseResult::Rejected(ErrorCode::InvalidArguments);
        }
        arguments.insert(spec.name.clone(), values);
    }
    if tokens.peek().is_some() {
        return ParseResult::Rejected(ErrorCode::InvalidArguments);
    }
    ParseResult::Command(ParsedCommand {
        command_id: descriptor.id.clone(),
        name_end: input.len() - text.len() + name.len(),
        arguments,
    })
}

/// Shell-like token grouping only. No expansion, execution, or filesystem access.
fn tokenize_arguments(input: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if escaped {
            token.push(ch);
            escaped = false;
            started = true;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            // Preserve path separators. Only consume escapes for explicit syntax.
            let syntax_escape = chars.peek().is_some_and(|next| {
                Some(*next) == quote
                    || (quote.is_none() && (next.is_whitespace() || matches!(next, '\'' | '"')))
            });
            if syntax_escape {
                escaped = true;
            } else {
                token.push(ch);
            }
            started = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                token.push(ch);
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            started = true;
        } else if ch.is_whitespace() {
            if started {
                tokens.push(std::mem::take(&mut token));
                started = false;
            }
        } else {
            token.push(ch);
            started = true;
        }
    }
    if quote.is_some() || escaped {
        return None;
    }
    if started {
        tokens.push(token);
    }
    Some(tokens)
}
