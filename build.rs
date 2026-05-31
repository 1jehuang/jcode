use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime};

fn main() {
    // ─── Proto compilation ──────────────────────────────────────────
    // Try to find protoc; download it if missing
    let protoc = resolve_protoc();
    if let Some(protoc_path) = protoc {
        let protoc_dir = protoc_path.parent().unwrap();
        println!("cargo:warning=protoc found at: {}", protoc_path.display());
        // SAFETY: build.rs runs single-threaded before any other code
        unsafe { std::env::set_var("PROTOC", &protoc_path); }
        // prost-build reads PROTOC_INCLUDE for the standard includes
        if let Some(include_dir) = find_include_dir(&protoc_dir) {
            unsafe { std::env::set_var("PROTOC_INCLUDE", &include_dir); }
        }

        tonic_build::configure()
            .build_server(true)
            .build_client(true)
            .compile(
                &["proto/carpai.proto", "proto/distributed.proto", "proto/parallax.proto"],
                &["proto/"],
            )
            .expect("Failed to compile proto files.");
    } else {
        println!("cargo:warning=protoc not found and could not be downloaded.");
        println!("cargo:warning=Set PROTOC env var to protoc binary path, or install protobuf compiler.");
        println!("cargo:warning=See: https://github.com/protocolbuffers/protobuf/releases");
        // Create empty distributed.rs to avoid build error
        let out_dir = std::env::var("OUT_DIR").unwrap_or_else(|_| ".".to_string());
        let dist_path = Path::new(&out_dir).join("distributed.rs");
        if !dist_path.exists() {
            fs::write(&dist_path, b"// protoc not available\n#[allow(dead_code)]\npub mod empty {}\n")
                .unwrap_or_default();
        }
    }

    // ─── Build versioning ───────────────────────────────────────────
    let pkg_version = env!("CARGO_PKG_VERSION");
    let base_version = parse_semver(pkg_version).unwrap_or((0, 0, 0));
    let build_semver = resolve_build_semver(base_version).unwrap_or_else(|err| {
        eprintln!("cargo:warning=failed to resolve auto build semver: {err}");
        pkg_version.to_string()
    });
    let (major, minor, patch) = parse_semver(&build_semver).unwrap_or(base_version);
    let base_semver = format!("{}.{}.{}", base_version.0, base_version.1, base_version.2);
    let update_semver = if explicit_build_semver_override().is_some() {
        build_semver.clone()
    } else {
        base_semver.clone()
    };

    let git_hash = env_or_metadata_or_git(
        "CARPAI_BUILD_GIT_HASH",
        "git_hash",
        ["rev-parse", "--short", "HEAD"],
    )
    .filter(|value| !value.is_empty())
    .unwrap_or_else(|| "unknown".to_string());

    let git_date = env_or_metadata_or_git(
        "CARPAI_BUILD_GIT_DATE",
        "git_date",
        ["log", "-1", "--format=%ci"],
    )
    .filter(|value| !value.is_empty())
    .unwrap_or_else(|| "unknown".to_string());

    let dirty = match std::env::var("CARPAI_BUILD_GIT_DIRTY") {
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "dirty"
        ),
        Err(_) => metadata_value("git_dirty")
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "dirty"
                )
            })
            .or_else(|| git_output(["status", "--porcelain"]).map(|output| !output.is_empty()))
            .unwrap_or(false),
    };

    let git_tag = env_or_metadata_or_git(
        "CARPAI_BUILD_GIT_TAG",
        "git_tag",
        ["describe", "--tags", "--always"],
    )
    .unwrap_or_default();

    let raw_log = std::env::var("CARPAI_BUILD_CHANGELOG_RAW")
        .ok()
        .or_else(|| metadata_value("changelog_raw"))
        .or_else(|| git_output(["log", "-700", "--format=%h|%ct|%D|%s"]))
        .unwrap_or_default();

    let changelog = raw_log
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '|');
            let hash = parts.next()?;
            let timestamp = parts.next().unwrap_or("");
            let decorations = parts.next().unwrap_or("");
            let subject = parts.next()?;
            let tag = decorations
                .split(',')
                .map(|d| d.trim())
                .find(|d| d.starts_with("tag: v"))
                .and_then(|d| d.strip_prefix("tag: "))
                .unwrap_or("");
            Some(format!(
                "{}\x1e{}\x1e{}\x1e{}",
                hash, tag, timestamp, subject
            ))
        })
        .collect::<Vec<_>>()
        .join("\x1f");

    let is_release = std::env::var("CARPAI_RELEASE_BUILD").is_ok();
    let version = if is_release {
        format!("v{}.{}.{} ({})", major, minor, patch, git_hash)
    } else if dirty {
        format!("v{}.{}.{}-dev ({}, dirty)", major, minor, patch, git_hash)
    } else {
        format!("v{}.{}.{}-dev ({})", major, minor, patch, git_hash)
    };

    println!("cargo:rustc-env=CARPAI_GIT_HASH={}", git_hash);
    println!("cargo:rustc-env=CARPAI_GIT_DATE={}", git_date);
    println!("cargo:rustc-env=CARPAI_VERSION={}", version);
    println!("cargo:rustc-env=CARPAI_SEMVER={}", build_semver);
    println!("cargo:rustc-env=CARPAI_BASE_SEMVER={}", base_semver);
    println!("cargo:rustc-env=CARPAI_UPDATE_SEMVER={}", update_semver);
    println!("cargo:rustc-env=CARPAI_GIT_TAG={}", git_tag);
    println!("cargo:rustc-env=CARPAI_CHANGELOG={}", changelog);

    if std::env::var("CARPAI_RELEASE_BUILD").is_ok() {
        println!("cargo:rustc-env=CARPAI_RELEASE_BUILD=1");
    }

    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/index");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=CARPAI_RELEASE_BUILD");
    println!("cargo:rerun-if-env-changed=CARPAI_BUILD_SEMVER");
}

/// Try to find protoc: check env var, PATH, or download to target dir
fn resolve_protoc() -> Option<PathBuf> {
    // 1. Check PROTOC env var
    if let Ok(path) = std::env::var("PROTOC") {
        let p = PathBuf::from(&path);
        if p.exists() {
            return Some(p);
        }
    }

    // 2. Check PATH
    if let Ok(output) = Command::new("protoc").arg("--version").output() {
        if output.status.success() {
            return which_protoc();
        }
    }

    // 3. Try to download to the target directory
    download_protoc()
}

fn which_protoc() -> Option<PathBuf> {
    let paths = std::env::var("PATH").unwrap_or_default();
    for dir in paths.split(';') {
        let candidate = PathBuf::from(dir).join("protoc.exe");
        if candidate.exists() {
            return Some(candidate);
        }
        let candidate_nix = PathBuf::from(dir).join("protoc");
        if candidate_nix.exists() {
            return Some(candidate_nix);
        }
    }
    None
}

/// Download protoc to CARGO_MANIFEST_DIR/target/protoc/
fn download_protoc() -> Option<PathBuf> {
    let target_dir = PathBuf::from(std::env::var("OUT_DIR").ok()?)
        .ancestors()
        .find(|p| p.file_name().and_then(|s| s.to_str()) == Some("target"))?
        .join("protoc-bin");

    let protoc_exe = target_dir.join("bin").join("protoc.exe");
    if protoc_exe.exists() {
        return Some(protoc_exe);
    }

    println!("cargo:warning=Downloading protoc to {} ...", target_dir.display());

    // Try PowerShell download (Windows)
    let url = "https://github.com/protocolbuffers/protobuf/releases/download/v28.0/protoc-28.0-win64.zip";
    let zip_path = target_dir.join("protoc.zip");

    let _ = fs::create_dir_all(&target_dir);
    let shell_url = url.replace("&", "^&");

    let ps_cmd = format!(
        r#"$ProgressPreference='SilentlyContinue'; \
        Invoke-WebRequest -Uri '{}' -OutFile '{}' -UseBasicParsing; \
        Expand-Archive -Path '{}' -DestinationPath '{}' -Force; \
        Remove-Item '{}' -Force"#,
        shell_url,
        zip_path.display(),
        zip_path.display(),
        target_dir.display(),
        zip_path.display(),
    );

    let result = Command::new("powershell")
        .args(["-NoProfile", "-Command", &ps_cmd])
        .output();

    match result {
        Ok(output) if output.status.success() && protoc_exe.exists() => {
            println!("cargo:warning=protoc downloaded successfully to {}", protoc_exe.display());
            Some(protoc_exe)
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            println!("cargo:warning=Failed to download protoc: {}", stderr);
            None
        }
        Err(e) => {
            println!("cargo:warning=Failed to run download command: {}", e);
            None
        }
    }
}

/// Find protoc include directory (for standard .proto files)
fn find_include_dir(protoc_dir: &Path) -> Option<String> {
    // Check common relative locations
    let candidates = [
        protoc_dir.join("..").join("include"),
        protoc_dir.parent()?.join("include"),
        protoc_dir.join("include"),
    ];
    for candidate in &candidates {
        if candidate.join("google").join("protobuf").join("descriptor.proto").exists() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

// ─── Version helpers (unchanged) ─────────────────────────────────────

fn parse_semver(value: &str) -> Option<(u32, u32, u32)> {
    let trimmed = value.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn explicit_build_semver_override() -> Option<String> {
    std::env::var("CARPAI_BUILD_SEMVER")
        .ok()
        .map(|value| value.trim().trim_start_matches('v').to_string())
        .filter(|value| parse_semver(value).is_some())
}

fn resolve_build_semver(base_version: (u32, u32, u32)) -> Result<String, String> {
    if let Some(explicit) = explicit_build_semver_override() {
        return Ok(explicit);
    }
    let next_patch = next_build_patch(base_version)?;
    Ok(format!("{}.{}.{}", base_version.0, base_version.1, next_patch))
}

fn next_build_patch(base_version: (u32, u32, u32)) -> Result<u32, String> {
    let counter_file = build_counter_file();
    if let Some(parent) = counter_file.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("create counter dir {}: {err}", parent.display()))?;
    }
    let lock_path = counter_file.with_extension("lock");
    let _lock = BuildCounterLock::acquire(&lock_path)?;
    let mut counters = load_patch_counters(&counter_file)
        .map_err(|err| format!("read counter file {}: {err}", counter_file.display()))?;
    let key = format!("{}.{}", base_version.0, base_version.1);
    let previous = counters.get(&key).copied().unwrap_or(base_version.2);
    let next = previous.max(base_version.2).saturating_add(1);
    counters.insert(key, next);
    save_patch_counters(&counter_file, &counters)
        .map_err(|err| format!("write counter file {}: {err}", counter_file.display()))?;
    Ok(next)
}

fn build_counter_file() -> PathBuf {
    if let Some(target_root) = target_root_from_out_dir() {
        return target_root.join("carpai-build").join("patch-counters.txt");
    }
    std::env::var("CARGO_MANIFEST_DIR")
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("target")
        .join("carpai-build")
        .join("patch-counters.txt")
}

fn target_root_from_out_dir() -> Option<PathBuf> {
    let out_dir = std::env::var("OUT_DIR").ok()?;
    let out_dir = PathBuf::from(out_dir);
    for ancestor in out_dir.ancestors() {
        if ancestor.file_name().and_then(|name| name.to_str()) == Some("target") {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn load_patch_counters(path: &Path) -> std::io::Result<std::collections::BTreeMap<String, u32>> {
    let mut counters = std::collections::BTreeMap::new();
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(counters),
        Err(err) => return Err(err),
    };
    for line in data.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some((key, value)) = line.split_once('=')
            && let Ok(value) = value.trim().parse::<u32>()
        {
            counters.insert(key.trim().to_string(), value);
        }
    }
    Ok(counters)
}

fn save_patch_counters(
    path: &Path,
    counters: &std::collections::BTreeMap<String, u32>,
) -> std::io::Result<()> {
    let contents = counters
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(path, format!("{contents}\n"))
}

struct BuildCounterLock { path: PathBuf }

impl BuildCounterLock {
    fn acquire(path: &Path) -> Result<Self, String> {
        const MAX_ATTEMPTS: usize = 200;
        const SLEEP_MS: u64 = 50;
        const STALE_SECS: u64 = 300;
        for _ in 0..MAX_ATTEMPTS {
            match fs::OpenOptions::new()
                .write(true).create_new(true).open(path)
            {
                Ok(_) => return Ok(Self { path: path.to_path_buf() }),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    if lock_is_stale(path, STALE_SECS) {
                        let _ = fs::remove_file(path);
                        continue;
                    }
                    thread::sleep(Duration::from_millis(SLEEP_MS));
                }
                Err(err) => return Err(format!("create lock {}: {err}", path.display())),
            }
        }
        Err(format!("timed out waiting for build counter lock {}", path.display()))
    }
}

impl Drop for BuildCounterLock {
    fn drop(&mut self) { let _ = fs::remove_file(&self.path); }
}

fn lock_is_stale(path: &Path, stale_after_secs: u64) -> bool {
    let Ok(metadata) = fs::metadata(path) else { return false; };
    let Ok(modified) = metadata.modified() else { return false; };
    let Ok(elapsed) = SystemTime::now().duration_since(modified) else { return false; };
    elapsed.as_secs() >= stale_after_secs
}

fn env_or_metadata_or_git<const N: usize>(
    env_name: &str, metadata_key: &str, git_args: [&str; N],
) -> Option<String> {
    std::env::var(env_name).ok()
        .or_else(|| metadata_value(metadata_key))
        .or_else(|| git_output(git_args))
        .map(|value| value.trim().to_string())
}

fn git_output<const N: usize>(args: [&str; N]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() { return None; }
    String::from_utf8(output.stdout).ok()
}

fn metadata_value(key: &str) -> Option<String> {
    let path = std::env::var("CARPAI_BUILD_METADATA_FILE").ok()?;
    let data = fs::read_to_string(path).ok()?;
    data.lines().find_map(|line| {
        let (entry_key, entry_value) = line.split_once('=')?;
        if entry_key == key { Some(entry_value.to_string()) } else { None }
    })
}
