//! `@file` mentions: parse the active mention token and list project files for
//! the composer's suggestion overlay.
//!
//! The file index is intentionally dependency-free and lightweight: it walks
//! the session working directory (skipping common build/VCS directories),
//! caches the result briefly in `App::file_mention_cache`, and filters/ranks by
//! path substring. Selecting a suggestion inserts `@<relative-path>` into the
//! prompt, which the agent can then read with its file tools.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a scanned file list is reused before walking the directory again.
pub(super) const CACHE_TTL: Duration = Duration::from_secs(5);
/// Upper bound on files collected from one project root.
const MAX_SCAN_FILES: usize = 8_000;
/// Upper bound on suggestions returned for one query (keeps filtering and
/// rendering cheap in very large repositories).
const MAX_SUGGESTIONS: usize = 200;
const MAX_DEPTH: usize = 24;
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".jcode",
    "target",
    "node_modules",
    "vendor",
    "dist",
    "build",
    "coverage",
    ".next",
    ".nuxt",
    ".cache",
    ".venv",
    "venv",
    "__pycache__",
    ".gradle",
    ".idea",
    ".vscode",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MentionToken {
    /// Byte offset of the leading `@`.
    pub(super) start: usize,
    /// Byte offset of the end of the mention token in the whole input.
    pub(super) end: usize,
    /// Text typed after `@` up to the cursor.
    pub(super) query: String,
}

#[derive(Debug)]
pub(super) struct FileMentionCache {
    pub(super) root: PathBuf,
    pub(super) built_at: Instant,
    pub(super) files: Vec<String>,
}

/// Return the `@...` token containing the cursor, if it starts at a word
/// boundary. Email addresses, URLs, and other mid-token `@` characters are not
/// mentions.
pub(super) fn active_mention_token(input: &str, cursor: usize) -> Option<MentionToken> {
    let cursor = cursor.min(input.len());
    if !input.is_char_boundary(cursor) {
        return None;
    }
    let before = &input[..cursor];
    let token_start = before
        .char_indices()
        .rev()
        .find_map(|(index, ch)| ch.is_whitespace().then_some(index + ch.len_utf8()))
        .unwrap_or(0);
    if !before[token_start..].starts_with('@') {
        return None;
    }
    let query = before[token_start + 1..].to_string();
    let rest = &input[cursor..];
    let tail_len = rest
        .char_indices()
        .find_map(|(index, ch)| ch.is_whitespace().then_some(index))
        .unwrap_or(rest.len());
    Some(MentionToken {
        start: token_start,
        end: cursor + tail_len,
        query,
    })
}

fn should_skip_dir(name: &str) -> bool {
    SKIPPED_DIRS
        .iter()
        .any(|skipped| skipped.eq_ignore_ascii_case(name))
}

fn path_has_unsupported_token_chars(path: &str) -> bool {
    path.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

/// Walk `root` and return sorted `/`-separated relative file paths.
pub(super) fn collect_files(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let root_depth = root.components().count();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if files.len() >= MAX_SCAN_FILES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        let mut subdirs = Vec::new();
        for entry in entries {
            if files.len() >= MAX_SCAN_FILES {
                break;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                if should_skip_dir(&name)
                    || path.components().count().saturating_sub(root_depth) >= MAX_DEPTH
                {
                    continue;
                }
                if path_has_unsupported_token_chars(&name) {
                    continue;
                }
                subdirs.push(path);
            } else if file_type.is_file() {
                if let Ok(relative) = path.strip_prefix(root) {
                    let relative = relative.to_string_lossy().replace('\\', "/");
                    if !relative.is_empty() && !path_has_unsupported_token_chars(&relative) {
                        files.push(relative);
                    }
                }
            }
        }
        for subdir in subdirs.into_iter().rev() {
            stack.push(subdir);
        }
    }
    files.sort();
    files
}

/// Filter and rank cached file paths for a typed query. Empty queries show
/// shallow files first; non-empty queries prefer basename matches.
pub(super) fn filter_files(files: &[String], query: &str) -> Vec<String> {
    let query = query.trim();
    if query.is_empty() {
        let mut ranked: Vec<(usize, &String)> = files
            .iter()
            .map(|path| (path.matches('/').count(), path))
            .collect();
        ranked.sort_by(|(depth_a, a), (depth_b, b)| {
            depth_a.cmp(depth_b).then_with(|| a.cmp(b))
        });
        return ranked
            .into_iter()
            .take(MAX_SUGGESTIONS)
            .map(|(_, path)| path.clone())
            .collect();
    }

    let query_lower = query.to_lowercase();
    let query_lower = query_lower.trim_start_matches("./");
    if query_lower.is_empty() {
        return filter_files(files, "");
    }
    let mut matched: Vec<(u8, usize, usize, &String)> = Vec::new();
    for path in files {
        let lower = path.to_lowercase();
        let basename = lower.rsplit('/').next().unwrap_or(&lower);
        let rank = if basename == query_lower {
            0
        } else if basename.starts_with(query_lower) {
            1
        } else if basename.contains(query_lower) {
            2
        } else if lower.starts_with(query_lower) {
            3
        } else if lower.contains(query_lower) {
            4
        } else {
            continue;
        };
        let position = lower.find(query_lower).unwrap_or(0);
        matched.push((rank, position, path.matches('/').count(), path));
    }
    matched.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(b.3))
    });
    matched
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|(_, _, _, path)| path.clone())
        .collect()
}

/// Short static label shown beside a suggestion in the command palette.
pub(super) fn file_kind(path: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    if extension.eq_ignore_ascii_case("rs") {
        "Rust"
    } else if extension.eq_ignore_ascii_case("md") {
        "Markdown"
    } else if extension.eq_ignore_ascii_case("toml") {
        "TOML"
    } else if extension.eq_ignore_ascii_case("json") {
        "JSON"
    } else if extension.eq_ignore_ascii_case("py") {
        "Python"
    } else if extension.eq_ignore_ascii_case("ts") || extension.eq_ignore_ascii_case("tsx") {
        "TypeScript"
    } else if extension.eq_ignore_ascii_case("js") || extension.eq_ignore_ascii_case("jsx") {
        "JavaScript"
    } else if extension.eq_ignore_ascii_case("go") {
        "Go"
    } else if extension.eq_ignore_ascii_case("sh") {
        "Shell"
    } else if extension.eq_ignore_ascii_case("yml") || extension.eq_ignore_ascii_case("yaml") {
        "YAML"
    } else if extension.eq_ignore_ascii_case("txt") {
        "Text"
    } else {
        "file"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_token_only_matches_boundary_at_mentions() {
        let input = "explain @src/ma";
        let token = active_mention_token(input, input.len()).unwrap();
        assert_eq!(token.start, 8);
        assert_eq!(token.end, input.len());
        assert_eq!(token.query, "src/ma");
        assert_eq!(&input[token.start..token.end], "@src/ma");

        let token = active_mention_token("@", 1).unwrap();
        assert_eq!(token.query, "");

        let embedded = "look @src/main.rs now";
        let token = active_mention_token(embedded, "look @src".len()).unwrap();
        assert_eq!(token.start, 5);
        assert_eq!(token.end, "look @src/main.rs".len());
        assert_eq!(token.query, "src");

        assert!(active_mention_token("mail me@example.com", 18).is_none());
        assert!(active_mention_token("https://example.com/@user", 26).is_none());
        assert!(active_mention_token("no mention here", 10).is_none());
    }

    #[test]
    fn collect_files_skips_heavy_dirs_and_whitespace_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("README.md"), "# demo").unwrap();
        std::fs::write(root.join(".env"), "A=B").unwrap();
        for skipped in ["target", ".git", "node_modules", ".jcode"] {
            std::fs::create_dir_all(root.join(skipped)).unwrap();
            std::fs::write(root.join(skipped).join("generated.rs"), "x").unwrap();
        }
        std::fs::create_dir_all(root.join("dir with space")).unwrap();
        std::fs::write(root.join("dir with space/file.rs"), "x").unwrap();

        let files = collect_files(root);
        assert!(files.contains(&"src/main.rs".to_string()), "{files:?}");
        assert!(files.contains(&"README.md".to_string()), "{files:?}");
        assert!(files.contains(&".env".to_string()), "{files:?}");
        for skipped in ["target/generated.rs", ".git/generated.rs", "node_modules/generated.rs", ".jcode/generated.rs", "dir with space/file.rs"] {
            assert!(!files.contains(&skipped.to_string()), "{files:?}");
        }
    }

    #[test]
    fn filter_files_ranks_basename_matches_and_empty_query_shallow_first() {
        let files = vec![
            "docs/main-guide.md".to_string(),
            "src/main.rs".to_string(),
            "main.rs".to_string(),
            "README.md".to_string(),
        ];
        assert_eq!(
            filter_files(&files, "main.rs"),
            vec!["main.rs".to_string(), "src/main.rs".to_string()]
        );
        assert_eq!(
            filter_files(&files, "main"),
            vec![
                "main.rs".to_string(),
                "src/main.rs".to_string(),
                "docs/main-guide.md".to_string()
            ]
        );
        assert_eq!(
            filter_files(&files, ""),
            vec![
                "README.md".to_string(),
                "main.rs".to_string(),
                "docs/main-guide.md".to_string(),
                "src/main.rs".to_string()
            ]
        );
        assert!(filter_files(&files, "nope").is_empty());
    }

    #[test]
    fn file_kind_labels_common_extensions() {
        assert_eq!(file_kind("src/main.rs"), "Rust");
        assert_eq!(file_kind("README.md"), "Markdown");
        assert_eq!(file_kind("Cargo.toml"), "TOML");
        assert_eq!(file_kind("src/app.tsx"), "TypeScript");
        assert_eq!(file_kind("script.sh"), "Shell");
        assert_eq!(file_kind("Makefile"), "file");
    }
}
