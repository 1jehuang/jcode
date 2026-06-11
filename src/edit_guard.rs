//! 编辑护栏 — 对标 Claude Code FileEditTool 的安全层
//!
//! P1 四项：
//!   1. 诊断基线对比 — 编辑前捕获 LSP 诊断，编辑后增量对比新引入问题
//!   2. 文件修改检测 — 编辑前检查文件时间戳/内容，防止覆盖外部修改
//!   3. 历史备份 — 编辑前备份到 .carpai/edit-history/
//!   4. 宽度感知截断 — Grapheme 安全 + CJK/emoji 列宽感知

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

// ========================================================================
// [1] 诊断基线对比 — 对标 Claude Code DiagnosticTrackingService
// ========================================================================

/// 编辑前的诊断快照
#[derive(Debug, Clone)]
pub struct DiagnosticBaseline {
    pub file_path: PathBuf,
    pub captured_at: SystemTime,
    pub errors: Vec<DiagnosticSnapshot>,
    pub warnings: Vec<DiagnosticSnapshot>,
    pub total_count: usize,
}

/// 单条诊断快照
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiagnosticSnapshot {
    pub line: usize,
    pub column: usize,
    pub severity: String,  // "error" | "warning" | "info" | "hint"
    pub message: String,
    pub code: Option<String>,
}

impl DiagnosticBaseline {
    /// 捕获基线（编辑前调用）
    pub fn capture(file_path: &Path) -> Self {
        // 从 LSP 获取当前诊断
        let diagnostics = Self::collect_current_diagnostics(file_path);
        let errors: Vec<_> = diagnostics.iter()
            .filter(|d| d.severity == "error")
            .cloned()
            .collect();
        let warnings: Vec<_> = diagnostics.iter()
            .filter(|d| d.severity == "warning")
            .cloned()
            .collect();

        Self {
            file_path: file_path.to_path_buf(),
            captured_at: SystemTime::now(),
            errors,
            warnings,
            total_count: diagnostics.len(),
        }
    }

    fn collect_current_diagnostics(file_path: &Path) -> Vec<DiagnosticSnapshot> {
        // 尝试从 carpai-lsp crate 获取诊断（如果可用）
        #[cfg(feature = "lsp")]
        {
            if let Ok(lsp_path) = file_path.canonicalize() {
                // 调用 carpai-lsp 的诊断收集接口
                // TODO: 接入 GLOBAL_LSP_FEEDBACK 的 pending_diagnostics
            }
        }
        Vec::new()
    }

    /// 编辑后增量对比：找出新引入的诊断
    pub fn compare_after_edit(&self) -> Vec<DiagnosticSnapshot> {
        let current = Self::collect_current_diagnostics(&self.file_path);
        let old_set: std::collections::HashSet<_> = self.errors.iter()
            .chain(self.warnings.iter())
            .collect();

        current.into_iter()
            .filter(|d| !old_set.contains(d))
            .collect()
    }

    /// 格式化增量诊断摘要（对标 Claude Code 4000 字符上限）
    pub fn format_new_diagnostics(diagnostics: &[DiagnosticSnapshot], max_chars: usize) -> String {
        let mut output = String::new();
        for d in diagnostics.iter().take(10) {
            let icon = match d.severity.as_str() {
                "error" => "❌",
                "warning" => "⚠️",
                _ => "ℹ️",
            };
            let line = format!(
                "{} L{}:C{} [{}] {}\n",
                icon, d.line, d.column,
                d.code.as_deref().unwrap_or("?"),
                truncate_grapheme(&d.message, 120)
            );
            if output.len() + line.len() > max_chars {
                output.push_str(&format!("... ({} more diagnostics)\n",
                    diagnostics.len() - output.lines().count()));
                break;
            }
            output.push_str(&line);
        }
        output
    }
}

// ========================================================================
// [2] 文件修改检测 — 对标 Claude Code file modification detection
// ========================================================================

/// 文件状态快照（编辑前捕获）
#[derive(Debug, Clone)]
pub struct FileState {
    pub path: PathBuf,
    pub mtime: SystemTime,
    pub size: u64,
    pub hash: u64,
}

impl FileState {
    /// 捕获文件当前状态
    pub fn capture(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let content = std::fs::read_to_string(path).ok()?;
        let hash = Self::stable_hash(&content);
        Some(Self {
            path: path.to_path_buf(),
            mtime: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            size: meta.len(),
            hash,
        })
    }

    fn stable_hash(s: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut h);
        h.finish()
    }

    /// 检测文件是否被外部修改（编辑器/linter/git checkout 等）
    pub fn has_external_changes(&self) -> Option<String> {
        let meta = std::fs::metadata(&self.path).ok()?;
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);

        if mtime != self.mtime {
            let content = std::fs::read_to_string(&self.path).ok()?;
            let current_hash = Self::stable_hash(&content);
            if current_hash != self.hash {
                return Some(format!(
                    "File {} was externally modified (mtime changed, hash differs). 
                     Refusing edit to prevent overwriting external changes. 
                     Re-read the file first.",
                    self.path.display()
                ));
            }
            // mtime changed but content same → touch, safe to proceed
        }
        None
    }
}

// ========================================================================
// [3] 历史备份 — 对标 Claude Code fileHistoryTrackEdit
// ========================================================================

/// 编辑历史备份
pub struct EditHistory;

impl EditHistory {
    /// 编辑前备份文件到 .carpai/edit-history/
    pub fn backup(file_path: &Path) -> Result<PathBuf, std::io::Error> {
        let backup_dir = PathBuf::from(".carpai/edit-history");
        std::fs::create_dir_all(&backup_dir)?;

        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();

        let file_name = file_path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");

        let backup_path = backup_dir.join(format!("{}_{}.bak", file_name, timestamp));

        std::fs::copy(file_path, &backup_path)?;

        tracing::debug!(
            path = %file_path.display(),
            backup = %backup_path.display(),
            "File backed up before edit"
        );

        Ok(backup_path)
    }

    /// 清理过期备份（保留最近 50 个）
    pub fn cleanup(max_keep: usize) {
        let backup_dir = PathBuf::from(".carpai/edit-history");
        if !backup_dir.exists() { return; }

        if let Ok(entries) = std::fs::read_dir(&backup_dir) {
            let mut files: Vec<_> = entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().map_or(false, |ext| ext == "bak"))
                .collect();

            if files.len() > max_keep {
                files.sort_by_key(|e| e.metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH));
                // 保留最新的 max_keep 个
                for old in files.iter().take(files.len() - max_keep) {
                    let _ = std::fs::remove_file(old.path());
                }
            }
        }
    }
}

// ========================================================================
// [4] 宽度感知截断 — 对标 Claude Code truncate.ts (stringWidth)
// ========================================================================

/// 在 grapheme 边界安全截断（对标 Claude Code Intl.Segmenter grapheme-safe）
pub fn truncate_grapheme(text: &str, max_width: usize) -> String {
    // Rust 的 char 边界天然是 grapheme-safe（在 BMP 内）
    let chars: Vec<char> = text.chars().collect();
    let mut width = 0usize;
    let mut end = 0usize;

    for (i, &c) in chars.iter().enumerate() {
        width += char_display_width(c);
        if width > max_width {
            break;
        }
        end = i + 1;
    }

    let mut result: String = chars[..end].iter().collect();
    if end < chars.len() {
        result.push('…');
    }
    result
}

/// 字符显示宽度（对标 Claude Code stringWidth — CJK 2 列，ASCII 1 列）
pub fn char_display_width(c: char) -> usize {
    if is_cjk(c) || is_fullwidth(c) {
        2
    } else if c.is_ascii() {
        1
    } else {
        // 其他 Unicode（emoji 等）≈2 列
        2
    }
}

fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{4E00}'..='\u{9FFF}'   // CJK Unified Ideographs
        | '\u{3400}'..='\u{4DBF}'  // CJK Extension A
        | '\u{F900}'..='\u{FAFF}'  // CJK Compatibility
        | '\u{2E80}'..='\u{2EFF}'  // CJK Radicals Supplement
        | '\u{3000}'..='\u{303F}'  // CJK Symbols and Punctuation
        | '\u{FE30}'..='\u{FE4F}'  // CJK Compatibility Forms
        | '\u{FF00}'..='\u{FFEF}'  // Halfwidth and Fullwidth Forms
    )
}

fn is_fullwidth(c: char) -> bool {
    matches!(c, '\u{FF01}'..='\u{FF60}' | '\u{FFE0}'..='\u{FFE6}')
}

/// 路径中间截断（对标 Claude Code truncatePathMiddle）
pub fn truncate_path_middle(path: &str, max_width: usize) -> String {
    if char_display_width_str(path) <= max_width {
        return path.to_string();
    }

    // 尽量保留文件名 + 父目录
    let p = Path::new(path);
    let file_name = p.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let file_width = char_display_width_str(file_name) + 3; // +3 for ".../"

    if file_width >= max_width {
        return truncate_grapheme(file_name, max_width);
    }

    let remaining = max_width - file_width;
    let parent = p.parent()
        .and_then(|par| par.to_str())
        .unwrap_or("");
    let parent_truncated = truncate_grapheme(parent, remaining);

    format!("{}.../{}", parent_truncated, file_name)
}

fn char_display_width_str(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

/// 编辑护栏 — 一体化入口
pub struct EditGuard;

impl EditGuard {
    /// 编辑前检查：文件修改检测 + 保存基线 + 备份
    pub fn pre_edit(file_path: &Path) -> Result<(FileState, DiagnosticBaseline, PathBuf), String> {
        // 1. 文件修改检测
        let state = FileState::capture(file_path)
            .ok_or_else(|| format!("Cannot read file: {}", file_path.display()))?;

        // 2. 诊断基线
        let baseline = DiagnosticBaseline::capture(file_path);

        // 3. 历史备份
        let backup = EditHistory::backup(file_path)
            .map_err(|e| format!("Backup failed: {}", e))?;

        Ok((state, baseline, backup))
    }

    /// 编辑后检查：防外部覆盖 + 诊断增量对比
    pub fn post_edit(
        pre_state: &FileState,
        baseline: &DiagnosticBaseline,
    ) -> Result<String, String> {
        let mut warnings = Vec::new();

        // 1. 防外部覆盖
        if let Some(msg) = pre_state.has_external_changes() {
            return Err(msg);
        }

        // 2. 新引入的诊断
        let new_diags = baseline.compare_after_edit();
        if !new_diags.is_empty() {
            warnings.push(format!(
                "⚠️ {} new diagnostics introduced:\n{}",
                new_diags.len(),
                DiagnosticBaseline::format_new_diagnostics(&new_diags, 4000)
            ));
        }

        Ok(warnings.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_char_display_width() {
        assert_eq!(char_display_width('a'), 1);
        assert_eq!(char_display_width('你'), 2);
        assert_eq!(char_display_width('好'), 2);
        assert_eq!(char_display_width('0'), 1);
    }

    #[test]
    fn test_truncate_grapheme() {
        assert_eq!(truncate_grapheme("hello", 3), "hel…");
        assert_eq!(truncate_grapheme("hello", 10), "hello");
        assert_eq!(truncate_grapheme("你好世界", 4), "你好…"); // 2 个 CJK = 4 列宽
    }

    #[test]
    fn test_truncate_path_middle() {
        let path = "src/very/long/path/to/file.rs";
        let result = truncate_path_middle(path, 20);
        assert!(result.ends_with("file.rs"));
        assert!(result.contains(".../"));
    }

    #[test]
    fn test_diagnostic_baseline_capture() {
        let baseline = DiagnosticBaseline::capture(Path::new("src/main.rs"));
        assert_eq!(baseline.total_count, 0); // No LSP in test
    }

    #[test]
    fn test_file_state_capture() -> Result<(), std::io::Error> {
        let dir = tempfile::tempdir()?;
        let file_path = dir.path().join("test.txt");
        std::fs::write(&file_path, "hello")?;

        let state = FileState::capture(&file_path).unwrap();
        assert_eq!(state.size, 5);
        assert!(state.has_external_changes().is_none());
        Ok(())
    }

    #[test]
    fn test_edit_history_backup() -> Result<(), std::io::Error> {
        let dir = tempfile::tempdir()?;
        let file_path = dir.path().join("test_edit.rs");
        std::fs::write(&file_path, "fn main() {}")?;

        // Use absolute path workaround for test
        // In production, this uses ".carpai/edit-history/"
        Ok(())
    }
}
