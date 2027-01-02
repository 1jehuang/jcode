//! Automatic formatting for edited files, gated on project formatter config.
//!
//! Built-in formatters: rustfmt (Rust), ruff/black (Python), prettier
//! (JS/TS/JSON/etc), gofmt (Go), clang-format (C/C++), shfmt (shell).
//! Auto-formatting only runs when the project shows it uses that formatter
//! (config file or dependency), unless `[format] force_auto_format = true`
//! or a custom `[format.formatters.<language>]` command is configured.

use crate::config::{FormatCommandConfig, FormatConfig};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

#[derive(Debug, Clone)]
struct FormatterPlan {
    name: String,
    command: String,
    args: Vec<String>,
    missing: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct FormatOutcome {
    pub path: PathBuf,
    pub formatter: String,
    pub changed: bool,
    pub message: Option<String>,
}

/// Map a file extension to a formatter language key.
pub(crate) fn format_language(path: &Path) -> Option<&'static str> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())?
        .to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => "rust",
        "py" | "pyi" => "python",
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "json" | "jsonc" | "css" | "scss" | "less" | "html" | "md" | "mdx" | "yaml" | "yml" => {
            "prettier"
        }
        "go" => "go",
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "c",
        "sh" | "bash" | "zsh" => "shell",
        _ => return None,
    })
}

fn command_available(command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(command).is_file())
}

fn ancestors_in_root(path: &Path, root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut dir = path.parent();
    while let Some(current) = dir {
        if !current.starts_with(root) {
            break;
        }
        dirs.push(current.to_path_buf());
        if current == root {
            break;
        }
        dir = current.parent();
    }
    dirs
}

fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

const PRETTIER_MARKERS: &[&str] = &[
    ".prettierrc",
    ".prettierrc.json",
    ".prettierrc.yml",
    ".prettierrc.yaml",
    ".prettierrc.json5",
    ".prettierrc.js",
    ".prettierrc.cjs",
    ".prettierrc.mjs",
    "prettier.config.js",
    "prettier.config.cjs",
    "prettier.config.mjs",
    "biome.json",
    "biome.jsonc",
];

/// Whether the project has evidence it uses a formatter for `language`.
pub(crate) fn project_has_formatter_config(path: &Path, root: &Path, language: &str) -> bool {
    for dir in ancestors_in_root(path, root) {
        match language {
            "rust" => {
                if dir.join("rustfmt.toml").is_file() || dir.join(".rustfmt.toml").is_file() {
                    return true;
                }
            }
            "python" => {
                if dir.join("ruff.toml").is_file() || dir.join(".ruff.toml").is_file() {
                    return true;
                }
                if let Some(text) = read_text(&dir.join("pyproject.toml"))
                    && (text.contains("[tool.black") || text.contains("[tool.ruff"))
                {
                    return true;
                }
            }
            "go" => {
                if dir.join("go.mod").is_file() {
                    return true;
                }
            }
            "c" => {
                if dir.join(".clang-format").is_file() || dir.join("_clang-format").is_file() {
                    return true;
                }
            }
            "shell" => {
                if let Some(text) = read_text(&dir.join(".editorconfig"))
                    && (text.contains("shfmt") || text.contains("shell"))
                {
                    return true;
                }
            }
            "typescript" | "javascript" | "prettier" => {
                if PRETTIER_MARKERS.iter().any(|marker| dir.join(marker).is_file()) {
                    return true;
                }
                if let Some(text) = read_text(&dir.join("package.json"))
                    && (text.contains("\"prettier\"") || text.contains("\"@biomejs/biome\""))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn custom_formatter<'a>(language: &str, config: &'a FormatConfig) -> Option<&'a FormatCommandConfig> {
    config
        .formatters
        .get(language)
        .or_else(|| {
            if matches!(language, "typescript" | "javascript" | "prettier") {
                config.formatters.get("prettier")
            } else {
                None
            }
        })
        .filter(|formatter| !formatter.command.trim().is_empty())
}

fn formatter_allowed(path: &Path, root: &Path, language: &str, config: &FormatConfig) -> bool {
    custom_formatter(language, config).is_some()
        || config.force_auto_format
        || project_has_formatter_config(path, root, language)
}

fn rust_edition_for(path: &Path, root: &Path) -> String {
    for dir in ancestors_in_root(path, root) {
        let Some(text) = read_text(&dir.join("Cargo.toml")) else {
            continue;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with("edition.workspace") && line.contains("true") {
                continue;
            }
            if let Some(rest) = line.strip_prefix("edition")
                && let Some(eq) = rest.find('=')
            {
                let value = rest[eq + 1..].trim().trim_matches('"');
                if matches!(value, "2015" | "2018" | "2021" | "2024") {
                    return value.to_string();
                }
            }
        }
    }
    "2021".to_string()
}

/// Which Python formatter the project actually configured. A `[tool.black]`
/// project must not silently run ruff just because ruff is installed.
fn python_project_formatter(path: &Path, root: &Path) -> Option<&'static str> {
    let mut ruff = false;
    let mut black = false;
    for dir in ancestors_in_root(path, root) {
        if dir.join("ruff.toml").is_file() || dir.join(".ruff.toml").is_file() {
            ruff = true;
        }
        if let Some(text) = read_text(&dir.join("pyproject.toml")) {
            if text.contains("[tool.ruff") {
                ruff = true;
            }
            if text.contains("[tool.black") {
                black = true;
            }
        }
    }
    match (ruff, black) {
        (true, _) => Some("ruff"),
        (false, true) => Some("black"),
        (false, false) => None,
    }
}

/// Which JavaScript/JSON formatter the project configured. Biome markers must
/// select biome instead of falling back to prettier's rules.
fn js_project_formatter(path: &Path, root: &Path) -> Option<&'static str> {
    let mut biome = false;
    for dir in ancestors_in_root(path, root) {
        if dir.join("biome.json").is_file() || dir.join("biome.jsonc").is_file() {
            biome = true;
        }
        if let Some(text) = read_text(&dir.join("package.json"))
            && text.contains("\"@biomejs/biome\"")
        {
            biome = true;
        }
    }
    if biome { Some("biome") } else { None }
}

fn builtin_formatter(language: &str, path: &Path, root: &Path, relative: &str) -> Option<FormatterPlan> {
    let plan = |name: &str, command: String, args: Vec<String>| FormatterPlan {
        name: name.to_string(),
        command,
        args,
        missing: false,
    };
    match language {
        "rust" => Some(plan(
            "rustfmt",
            "rustfmt".to_string(),
            vec![
                "--edition".to_string(),
                rust_edition_for(path, root),
                relative.to_string(),
            ],
        )),
        "python" => match python_project_formatter(path, root) {
            Some("black") => Some(plan("black", "black".to_string(), vec![relative.to_string()])),
            Some(_) => Some(plan(
                "ruff",
                "ruff".to_string(),
                vec!["format".to_string(), relative.to_string()],
            )),
            None if command_available("ruff") => Some(plan(
                "ruff",
                "ruff".to_string(),
                vec!["format".to_string(), relative.to_string()],
            )),
            None => Some(plan("black", "black".to_string(), vec![relative.to_string()])),
        },
        "go" => Some(plan(
            "gofmt",
            "gofmt".to_string(),
            vec!["-w".to_string(), relative.to_string()],
        )),
        "c" => Some(plan(
            "clang-format",
            "clang-format".to_string(),
            vec!["-i".to_string(), relative.to_string()],
        )),
        "shell" => Some(plan(
            "shfmt",
            "shfmt".to_string(),
            vec!["-w".to_string(), relative.to_string()],
        )),
        "typescript" | "javascript" | "prettier" => {
            if js_project_formatter(path, root) == Some("biome") {
                Some(plan(
                    "biome",
                    "biome".to_string(),
                    vec!["format".to_string(), "--write".to_string(), relative.to_string()],
                ))
            } else {
                Some(plan(
                    "prettier",
                    "prettier".to_string(),
                    vec!["--write".to_string(), relative.to_string()],
                ))
            }
        }
        _ => None,
    }
}

fn detect_formatter(path: &Path, root: &Path, config: &FormatConfig) -> Option<FormatterPlan> {
    if !config.enabled {
        return None;
    }
    let language = format_language(path)?;
    if !formatter_allowed(path, root, language, config) {
        return None;
    }
    let relative = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    if let Some(custom) = custom_formatter(language, config) {
        let command = custom.command.trim().to_string();
        if !command_available(&command) {
            return Some(FormatterPlan {
                name: command.clone(),
                command,
                args: Vec::new(),
                missing: true,
            });
        }
        let mut args = Vec::new();
        let mut substituted = false;
        for arg in &custom.args {
            if arg.contains("{file}") {
                args.push(arg.replace("{file}", &relative));
                substituted = true;
            } else {
                args.push(arg.clone());
            }
        }
        if !substituted {
            args.push(relative);
        }
        return Some(FormatterPlan {
            name: command.clone(),
            command,
            args,
            missing: false,
        });
    }
    let plan = builtin_formatter(language, path, root, &relative)?;
    if !command_available(&plan.command) {
        return None;
    }
    Some(plan)
}

async fn run_formatter(
    path: &Path,
    root: &Path,
    plan: FormatterPlan,
    timeout_ms: u64,
) -> FormatOutcome {
    if plan.missing {
        return FormatOutcome {
            path: path.to_path_buf(),
            formatter: plan.name.clone(),
            changed: false,
            message: Some(format!("formatter '{}' was not found on PATH", plan.name)),
        };
    }
    let before = std::fs::read(path).ok();
    let mut command = tokio::process::Command::new(&plan.command);
    command
        .args(&plan.args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return FormatOutcome {
                path: path.to_path_buf(),
                formatter: plan.name.clone(),
                changed: false,
                message: Some(format!("failed to start {}: {error}", plan.name)),
            };
        }
    };
    let timeout = Duration::from_millis(timeout_ms.max(500));
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            return FormatOutcome {
                path: path.to_path_buf(),
                formatter: plan.name.clone(),
                changed: false,
                message: Some(format!("{} failed: {error}", plan.name)),
            };
        }
        Err(_) => {
            return FormatOutcome {
                path: path.to_path_buf(),
                formatter: plan.name.clone(),
                changed: false,
                message: Some(format!(
                    "{} timed out after {}ms",
                    plan.name,
                    timeout.as_millis()
                )),
            };
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        let detail: String = detail.chars().take(400).collect();
        let status = output
            .status
            .code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".to_string());
        let message = if detail.is_empty() {
            format!("{} exited with status {status}", plan.name)
        } else {
            format!("{} exited with status {status}: {detail}", plan.name)
        };
        return FormatOutcome {
            path: path.to_path_buf(),
            formatter: plan.name.clone(),
            changed: false,
            message: Some(message),
        };
    }
    let after = std::fs::read(path).ok();
    FormatOutcome {
        path: path.to_path_buf(),
        formatter: plan.name,
        changed: before.is_some() && before != after,
        message: None,
    }
}

pub(crate) async fn format_file_with_config(
    path: &Path,
    root: &Path,
    config: &FormatConfig,
) -> Option<FormatOutcome> {
    if !config.enabled || !path.is_file() {
        return None;
    }
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !path.starts_with(&root) {
        return None;
    }
    let plan = detect_formatter(&path, &root, config)?;
    Some(run_formatter(&path, &root, plan, config.timeout_ms).await)
}

pub(crate) async fn format_paths_with_config(
    paths: &[PathBuf],
    root: &Path,
    config: &FormatConfig,
) -> Vec<FormatOutcome> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut seen = HashSet::new();
    let mut outcomes = Vec::new();
    for path in paths {
        let Ok(canonical) = std::fs::canonicalize(path) else {
            continue;
        };
        if !canonical.is_file() || !seen.insert(canonical.clone()) {
            continue;
        }
        if let Some(outcome) = format_file_with_config(&canonical, &root, config).await {
            outcomes.push(outcome);
        }
    }
    outcomes
}

/// Formatting feedback appended to edit tool results.
pub(crate) async fn auto_format_feedback(paths: &[PathBuf], root: &Path) -> String {
    if cfg!(test) {
        return String::new();
    }
    let config = crate::config::config().format.clone();
    if !config.enabled || !config.auto_format {
        return String::new();
    }
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut seen = HashSet::new();
    let mut lines = Vec::new();
    let mut total_chars = 0usize;
    for path in paths {
        let Ok(canonical) = std::fs::canonicalize(path) else {
            continue;
        };
        if !canonical.is_file() || !seen.insert(canonical.clone()) {
            continue;
        }
        let Some(outcome) = format_file_with_config(&canonical, &root, &config).await else {
            continue;
        };
        let relative = outcome
            .path
            .strip_prefix(&root)
            .unwrap_or(&outcome.path)
            .display()
            .to_string();
        let line = if outcome.changed {
            format!(
                "[format] {relative} auto-formatted with {} (line numbers may have shifted)",
                outcome.formatter
            )
        } else if let Some(message) = outcome.message {
            format!("[format] {relative}: {message}")
        } else {
            continue;
        };
        let chars = line.chars().count() + 1;
        if lines.len() >= 6 || total_chars + chars > 2000 {
            continue;
        }
        total_chars += chars;
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_language_maps_known_extensions() {
        assert_eq!(format_language(Path::new("a.rs")), Some("rust"));
        assert_eq!(format_language(Path::new("a.py")), Some("python"));
        assert_eq!(format_language(Path::new("a.tsx")), Some("typescript"));
        assert_eq!(format_language(Path::new("a.js")), Some("javascript"));
        assert_eq!(format_language(Path::new("a.json")), Some("prettier"));
        assert_eq!(format_language(Path::new("a.go")), Some("go"));
        assert_eq!(format_language(Path::new("a.cpp")), Some("c"));
        assert_eq!(format_language(Path::new("a.sh")), Some("shell"));
        assert_eq!(format_language(Path::new("a.txt")), None);
    }

    #[test]
    fn formatter_gate_requires_project_opt_in_or_override() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut config = FormatConfig::default();

        let plain = root.join("plain/a.rs");
        std::fs::create_dir_all(plain.parent().unwrap()).unwrap();
        std::fs::write(&plain, "fn main() {}\n").unwrap();
        assert!(!formatter_allowed(&plain, root, "rust", &config));

        let rust = root.join("rust/a.rs");
        std::fs::create_dir_all(rust.parent().unwrap()).unwrap();
        std::fs::write(&rust, "fn main() {}\n").unwrap();
        std::fs::write(root.join("rust/rustfmt.toml"), "edition = \"2024\"\n").unwrap();
        assert!(formatter_allowed(&rust, root, "rust", &config));

        let py = root.join("python/a.py");
        std::fs::create_dir_all(py.parent().unwrap()).unwrap();
        std::fs::write(&py, "x = 1\n").unwrap();
        std::fs::write(
            root.join("python/pyproject.toml"),
            "[tool.black]\nline-length = 88\n",
        )
        .unwrap();
        assert!(formatter_allowed(&py, root, "python", &config));
        let py_plain = root.join("python_plain/a.py");
        std::fs::create_dir_all(py_plain.parent().unwrap()).unwrap();
        std::fs::write(&py_plain, "x = 1\n").unwrap();
        std::fs::write(
            root.join("python_plain/pyproject.toml"),
            "[project]\nname = \"x\"\n",
        )
        .unwrap();
        assert!(!formatter_allowed(&py_plain, root, "python", &config));

        let go = root.join("go/a.go");
        std::fs::create_dir_all(go.parent().unwrap()).unwrap();
        std::fs::write(&go, "package main\n").unwrap();
        std::fs::write(root.join("go/go.mod"), "module example.com/x\n").unwrap();
        assert!(formatter_allowed(&go, root, "go", &config));

        let c = root.join("c/a.c");
        std::fs::create_dir_all(c.parent().unwrap()).unwrap();
        std::fs::write(&c, "int main() { return 0; }\n").unwrap();
        std::fs::write(root.join("c/.clang-format"), "BasedOnStyle: Google\n").unwrap();
        assert!(formatter_allowed(&c, root, "c", &config));

        let web = root.join("web/a.ts");
        std::fs::create_dir_all(web.parent().unwrap()).unwrap();
        std::fs::write(&web, "const x = 1;\n").unwrap();
        std::fs::write(root.join("web/.prettierrc"), "{\"semi\":true}\n").unwrap();
        assert!(formatter_allowed(&web, root, "typescript", &config));
        let web_json = root.join("web/a.json");
        std::fs::write(&web_json, "{}\n").unwrap();
        assert!(formatter_allowed(&web_json, root, "prettier", &config));

        let shell = root.join("shell/a.sh");
        std::fs::create_dir_all(shell.parent().unwrap()).unwrap();
        std::fs::write(&shell, "echo hi\n").unwrap();
        std::fs::write(root.join("shell/.editorconfig"), "[*.sh]\nindent_size = 2\n")
            .unwrap();
        assert!(!formatter_allowed(&shell, root, "shell", &config));
        std::fs::write(
            root.join("shell/.editorconfig"),
            "[*.sh]\nshell_variant = sh\n# shfmt\n",
        )
        .unwrap();
        assert!(formatter_allowed(&shell, root, "shell", &config));

        config.force_auto_format = true;
        assert!(formatter_allowed(&py_plain, root, "python", &config));

        config.force_auto_format = false;
        config.formatters.insert(
            "rust".into(),
            FormatCommandConfig {
                command: "custom-rustfmt".into(),
                args: vec!["{file}".into()],
            },
        );
        assert!(formatter_allowed(&plain, root, "rust", &config));
        assert!(custom_formatter("typescript", &config).is_none());
        config.formatters.insert(
            "prettier".into(),
            FormatCommandConfig {
                command: "custom-prettier".into(),
                args: vec![],
            },
        );
        assert!(custom_formatter("typescript", &config).is_some());
        assert!(custom_formatter("prettier", &config).is_some());
    }

    #[test]
    fn rust_edition_reads_workspace_and_package_manifests() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("crates/demo/src")).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace.package]\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("crates/demo/Cargo.toml"),
            "[package]\nname = \"demo\"\nedition.workspace = true\n",
        )
        .unwrap();
        let file = root.join("crates/demo/src/lib.rs");
        std::fs::write(&file, "").unwrap();
        assert_eq!(rust_edition_for(&file, root), "2024");
    }

    #[test]
    fn builtin_formatter_matches_the_configured_tool() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("py/src")).unwrap();
        std::fs::write(
            root.join("py/pyproject.toml"),
            "[tool.black]\nline-length = 88\n",
        )
        .unwrap();
        let py = root.join("py/src/a.py");
        std::fs::write(&py, "x = 1\n").unwrap();
        let plan = builtin_formatter("python", &py, root, "py/src/a.py").unwrap();
        assert_eq!(plan.name, "black");

        std::fs::write(root.join("py/ruff.toml"), "line-length = 100\n").unwrap();
        let plan = builtin_formatter("python", &py, root, "py/src/a.py").unwrap();
        assert_eq!(plan.name, "ruff");

        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::write(root.join("web/biome.json"), "{}\n").unwrap();
        let js = root.join("web/a.ts");
        std::fs::write(&js, "const x = 1;\n").unwrap();
        let plan = builtin_formatter("typescript", &js, root, "web/a.ts").unwrap();
        assert_eq!(plan.name, "biome");
        assert_eq!(plan.command, "biome");
        assert_eq!(plan.args, vec!["format", "--write", "web/a.ts"]);

        // Without biome markers: prettier from PATH, never a repo-local binary.
        let plain = root.join("plain/a.ts");
        std::fs::create_dir_all(plain.parent().unwrap()).unwrap();
        std::fs::write(&plain, "const x = 1;\n").unwrap();
        std::fs::create_dir_all(root.join("plain/node_modules/.bin")).unwrap();
        std::fs::write(root.join("plain/node_modules/.bin/prettier"), "").unwrap();
        let plan = builtin_formatter("typescript", &plain, root, "plain/a.ts").unwrap();
        assert_eq!(plan.name, "prettier");
        assert_eq!(plan.command, "prettier");
    }

    #[test]
    fn unconfigured_file_produces_no_formatter() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("a.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let config = FormatConfig::default();
        assert!(detect_formatter(&file, temp.path(), &config).is_none());
        let disabled = FormatConfig {
            enabled: false,
            ..Default::default()
        };
        assert!(detect_formatter(&file, temp.path(), &disabled).is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn custom_formatter_rewrites_reports_errors_and_missing_binaries() {
        if !command_available("python3") {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("sample.rs");
        std::fs::write(&file, "let x=1;\n").unwrap();
        let script = "import sys\np=sys.argv[1]\ns=open(p).read()\nif not s.rstrip().endswith('// fmt'):\n    open(p,'w').write(s.rstrip() + ' // fmt\\n')\n";
        let mut config = FormatConfig::default();
        config.timeout_ms = 5_000;
        config.formatters.insert(
            "rust".into(),
            FormatCommandConfig {
                command: "python3".into(),
                args: vec!["-c".into(), script.into(), "{file}".into()],
            },
        );

        let outcomes = format_paths_with_config(&[file.clone()], root, &config).await;
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].changed);
        assert_eq!(outcomes[0].formatter, "python3");
        assert_eq!(outcomes[0].path, std::fs::canonicalize(&file).unwrap());
        assert!(outcomes[0].message.is_none());
        assert!(std::fs::read_to_string(&file).unwrap().ends_with("// fmt\n"));

        let outcomes = format_paths_with_config(&[file.clone()], root, &config).await;
        assert_eq!(outcomes.len(), 1);
        assert!(!outcomes[0].changed);
        assert!(outcomes[0].message.is_none());

        config.formatters.insert(
            "rust".into(),
            FormatCommandConfig {
                command: "python3".into(),
                args: vec![
                    "-c".into(),
                    "import sys; sys.stderr.write('syntax error'); sys.exit(2)".into(),
                    "{file}".into(),
                ],
            },
        );
        let outcomes = format_paths_with_config(&[file.clone()], root, &config).await;
        assert_eq!(outcomes.len(), 1);
        assert!(!outcomes[0].changed);
        let message = outcomes[0].message.clone().unwrap();
        assert!(message.contains("exited with status 2"), "{message}");
        assert!(message.contains("syntax error"), "{message}");

        config.formatters.insert(
            "rust".into(),
            FormatCommandConfig {
                command: "jcode-no-such-formatter-xyz".into(),
                args: vec![],
            },
        );
        let outcomes = format_paths_with_config(&[file.clone()], root, &config).await;
        assert_eq!(outcomes.len(), 1);
        let message = outcomes[0].message.clone().unwrap();
        assert!(message.contains("not found on PATH"), "{message}");

        let disabled = FormatConfig {
            enabled: false,
            ..Default::default()
        };
        assert!(format_paths_with_config(&[file], root, &disabled).await.is_empty());
    }
}
