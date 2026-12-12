//! Fallback client identity for clients that predate the
//! `x-jcode-client-version` / `x-jcode-client-os` headers.
//!
//! Every Jcode client opens a conversation with a `# Session Context`
//! reminder containing `OS: <os>` and `Jcode version: v<semver> (...)`.
//! Only those two self-reported, validated tokens are extracted; nothing else
//! from the conversation is retained.

use super::TurnRequest;
use serde_json::Value;

pub(super) fn client_env(value: &str) -> Option<String> {
    (value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        }))
    .then(|| value.to_ascii_lowercase())
}
pub(super) const CLIENT_OS_HEADER: &str = "x-jcode-client-os";
pub(super) fn client_os(value: &str) -> Option<&'static str> {
    const SYSTEMS: &[&str] = &[
        "linux",
        "macos",
        "windows",
        "android",
        "ios",
        "freebsd",
        "openbsd",
        "netbsd",
        "dragonfly",
        "illumos",
        "solaris",
        "aix",
        "haiku",
        "hurd",
        "redox",
        "fuchsia",
        "visionos",
        "tvos",
        "watchos",
    ];
    if value.len() > 16 {
        return None;
    }
    SYSTEMS
        .iter()
        .copied()
        .find(|os| value.eq_ignore_ascii_case(os))
}
pub(super) fn client_version(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')))
    .then_some(value)
}

/// Number of leading history messages searched for the context reminder.
const HISTORY_SCAN: usize = 4;
/// The context reminder is short and sits at the start of a message.
const TEXT_SCAN_BYTES: usize = 4096;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ReportedIdentity {
    pub version: Option<String>,
    pub os: Option<&'static str>,
}

pub(super) fn from_turn(req: &TurnRequest) -> ReportedIdentity {
    let mut found = ReportedIdentity::default();
    let mut consider = |text: &str| {
        if found.version.is_some() && found.os.is_some() {
            return;
        }
        let parsed = from_text(text);
        if found.version.is_none() {
            found.version = parsed.version;
        }
        if found.os.is_none() {
            found.os = parsed.os;
        }
    };
    consider(&req.prompt);
    if let Some(ctx) = &req.context {
        if let Some(current) = &ctx.current_message {
            for_each_text(current, &mut consider);
        }
        for message in ctx.history.iter().take(HISTORY_SCAN) {
            for_each_text(message, &mut consider);
        }
    }
    found
}

fn for_each_text(message: &Value, f: &mut impl FnMut(&str)) {
    if message["role"].as_str() != Some("user") {
        return;
    }
    match &message["content"] {
        Value::String(text) => f(text),
        Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).for_each(f),
        _ => {}
    }
}

fn from_text(text: &str) -> ReportedIdentity {
    let mut out = ReportedIdentity::default();
    let Some(start) = text.find("# Session Context") else {
        return out;
    };
    let mut end = (start + TEXT_SCAN_BYTES).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let block = &text[start..end];
    let block = block.split("</system-reminder>").next().unwrap_or(block);
    for line in block.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Jcode version:") {
            let token = rest.split_whitespace().next().unwrap_or("");
            let token = token.strip_prefix('v').unwrap_or(token);
            out.version = client_version(token).map(str::to_owned);
        } else if let Some(rest) = line.strip_prefix("OS:") {
            out.os = client_os(rest.trim());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CONTEXT: &str = "<system-reminder>\n# Session Context\nDate: 2026-12-09\nOS: linux\nArchitecture: aarch64\nJcode version: v1.5.0 (bcbc2f5fd) (bcbc2f5fd)\nWorking directory: /root\n</system-reminder>";

    fn turn(prompt: &str, history: Value) -> TurnRequest {
        serde_json::from_value(json!({
            "prompt": prompt,
            "context": {"history": history}
        }))
        .unwrap()
    }

    #[test]
    fn reads_identity_from_first_history_message() {
        let req = turn(
            "is llama better than ollama",
            json!([
                {"role": "user", "content": [{"type": "text", "text": CONTEXT}]},
                {"role": "assistant", "content": [{"type": "text", "text": "OS: windows"}]}
            ]),
        );
        assert_eq!(
            from_turn(&req),
            ReportedIdentity {
                version: Some("1.5.0".into()),
                os: Some("linux"),
            }
        );
    }

    #[test]
    fn ignores_text_outside_a_context_block_and_invalid_tokens() {
        let req = turn("OS: macos\nJcode version: v9.9.9", json!([]));
        assert_eq!(from_turn(&req), ReportedIdentity::default());
        let forged = "# Session Context\nOS: plan9; rm\nJcode version: v1.0<script>\n";
        assert_eq!(from_text(forged), ReportedIdentity::default());
    }

    #[test]
    fn reads_identity_from_the_prompt_itself() {
        let got = from_text(CONTEXT);
        assert_eq!(got.version.as_deref(), Some("1.5.0"));
        assert_eq!(got.os, Some("linux"));
    }
}
