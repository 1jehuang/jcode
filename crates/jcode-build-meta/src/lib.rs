//! Build and runtime version metadata for jcode.
//!
//! The build script (`build.rs`) computes git- and version-derived values and
//! emits them via `cargo:rustc-env`. Most binaries use those compile-time values.
//! A fast local release may wrap an already-built selfdev binary and set
//! `JCODE_RUNTIME_RELEASE_SEMVER`; the accessor functions below then present the
//! tagged release identity without recompiling the dependency graph solely to
//! change version strings.
#![deny(unsafe_code)]

use std::sync::OnceLock;

#[path = "../build_inputs.rs"]
mod build_inputs;

/// Compile-time human-readable version string, e.g. `v0.14.6-dev (abc1234)`.
pub const VERSION: &str = env!("JCODE_VERSION");
/// Short git hash of the build commit, e.g. `abc1234` (or `unknown`).
pub const GIT_HASH: &str = env!("JCODE_GIT_HASH");
/// Commit date/time of the build commit (or `unknown`).
pub const GIT_DATE: &str = env!("JCODE_GIT_DATE");
/// `1` when the build tree had uncommitted changes, else `0`.
pub const GIT_DIRTY: &str = env!("JCODE_GIT_DIRTY");
/// `1` when the build commit is contained in the upstream main branch, else `0`.
pub const GIT_ON_MAIN: &str = env!("JCODE_GIT_ON_MAIN");
/// `git describe --tags --always` output (may be empty).
pub const GIT_TAG: &str = env!("JCODE_GIT_TAG");
/// Compile-time auto-incrementing build semver (dev) or explicit release semver.
pub const SEMVER: &str = env!("JCODE_SEMVER");
/// Compile-time base semver taken from the root `Cargo.toml` package version.
pub const BASE_SEMVER: &str = env!("JCODE_BASE_SEMVER");
/// Compile-time semver used for update comparisons.
pub const UPDATE_SEMVER: &str = env!("JCODE_UPDATE_SEMVER");
/// Encoded changelog (record/unit separated). See build.rs for the format.
pub const CHANGELOG: &str = env!("JCODE_CHANGELOG");
/// Compile-time root crate package version.
pub const PKG_VERSION: &str = env!("JCODE_PKG_VERSION");

static RUNTIME_RELEASE_SEMVER: OnceLock<Option<String>> = OnceLock::new();
static RUNTIME_VERSION: OnceLock<Option<String>> = OnceLock::new();
static RUNTIME_GIT_HASH: OnceLock<Option<String>> = OnceLock::new();
static RUNTIME_GIT_DATE: OnceLock<Option<String>> = OnceLock::new();
static RUNTIME_GIT_TAG: OnceLock<Option<String>> = OnceLock::new();

fn parse_release_semver(value: &str) -> Option<String> {
    build_inputs::release_semver(value)
}

/// Optional release semver supplied by the fast-release wrapper at process start.
pub fn runtime_release_semver() -> Option<&'static str> {
    RUNTIME_RELEASE_SEMVER
        .get_or_init(|| {
            jcode_env::var("JCODE_RUNTIME_RELEASE_SEMVER")
                .ok()
                .and_then(|value| parse_release_semver(&value))
        })
        .as_deref()
}

/// Human-readable runtime version, honoring a fast-release wrapper override.
pub fn version() -> &'static str {
    RUNTIME_VERSION
        .get_or_init(|| {
            runtime_release_semver().map(|semver| format!("v{semver} ({})", git_hash()))
        })
        .as_deref()
        .unwrap_or(VERSION)
}

fn runtime_identity_value(name: &str) -> Option<String> {
    jcode_env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Runtime git hash, honoring the fast-release wrapper identity.
pub fn git_hash() -> &'static str {
    RUNTIME_GIT_HASH
        .get_or_init(|| runtime_identity_value("JCODE_RUNTIME_RELEASE_GIT_HASH"))
        .as_deref()
        .unwrap_or(GIT_HASH)
}

/// Runtime git date, honoring the fast-release wrapper identity.
pub fn git_date() -> &'static str {
    RUNTIME_GIT_DATE
        .get_or_init(|| runtime_identity_value("JCODE_RUNTIME_RELEASE_GIT_DATE"))
        .as_deref()
        .unwrap_or(GIT_DATE)
}

/// Runtime git tag, honoring the fast-release wrapper identity.
pub fn git_tag() -> &'static str {
    RUNTIME_GIT_TAG
        .get_or_init(|| runtime_identity_value("JCODE_RUNTIME_RELEASE_GIT_TAG"))
        .as_deref()
        .unwrap_or(GIT_TAG)
}

/// Runtime build semver, honoring a fast-release wrapper override.
pub fn semver() -> &'static str {
    runtime_release_semver().unwrap_or(SEMVER)
}

/// Runtime base semver, honoring a fast-release wrapper override.
pub fn base_semver() -> &'static str {
    runtime_release_semver().unwrap_or(BASE_SEMVER)
}

/// Runtime update-comparison semver, honoring a fast-release wrapper override.
pub fn update_semver() -> &'static str {
    runtime_release_semver().unwrap_or(UPDATE_SEMVER)
}

/// Runtime package version, honoring a fast-release wrapper override.
pub fn pkg_version() -> &'static str {
    runtime_release_semver().unwrap_or(PKG_VERSION)
}

/// Whether this process should behave as a release build.
pub fn is_release_build() -> bool {
    option_env!("JCODE_RELEASE_BUILD").is_some() || runtime_release_semver().is_some()
}

/// Self-reported build provenance as semver build metadata (no leading `+`):
/// `release.<hash>` for release builds, `<hash>` for clean source builds, and
/// `<hash>.dirty` when built with uncommitted edits. Not tamper-proof.
pub fn provenance() -> String {
    provenance_tag(is_release_build(), git_hash(), GIT_DIRTY == "1")
}

fn provenance_tag(release: bool, hash: &str, dirty: bool) -> String {
    let hash: String = hash
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(16)
        .collect();
    let hash = if hash.is_empty() {
        "unknown".into()
    } else {
        hash
    };
    match (release, dirty) {
        (true, _) => format!("release.{hash}"),
        (false, true) => format!("{hash}.dirty"),
        (false, false) => hash,
    }
}

/// Client version plus provenance, e.g. `1.6.0+abc1234.dirty`.
pub fn semver_with_provenance() -> String {
    format!("{}+{}", semver(), provenance())
}

/// Client version plus provenance and client flags: `.main` when a source
/// build's commit is on the main branch (else `.branch`), `.au` when
/// auto-update is enabled (else `.noau`).
/// e.g. `1.6.0+abc1234.main.au`. Self-reported display metadata only.
pub fn semver_with_provenance_flags(auto_update: bool) -> String {
    let mut out = semver_with_provenance();
    if !is_release_build() {
        // Unmodified main build: commit on main and no uncommitted changes.
        out.push_str(if GIT_ON_MAIN == "1" && GIT_DIRTY != "1" {
            ".main"
        } else {
            ".branch"
        });
    }
    out.push_str(if auto_update { ".au" } else { ".noau" });
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn provenance_tags_are_semver_build_metadata() {
        use super::provenance_tag;
        assert_eq!(provenance_tag(true, "abc1234", true), "release.abc1234");
        assert_eq!(provenance_tag(false, "abc1234", false), "abc1234");
        assert_eq!(provenance_tag(false, "abc1234", true), "abc1234.dirty");
        assert_eq!(provenance_tag(false, "", false), "unknown");
        let v = format!("1.6.0+{}", provenance_tag(false, "ab c;12", true));
        assert_eq!(v, "1.6.0+abc12.dirty");
    }

    use super::parse_release_semver;

    #[test]
    fn forwarded_tag_distance_matches_compiled_dev_version() {
        if option_env!("JCODE_BUILD_SEMVER").is_some() {
            return;
        }
        let base = super::build_inputs::semver_core(super::BASE_SEMVER).unwrap();
        if let Some(offset) = super::build_inputs::base_tag_offset(super::GIT_TAG, base) {
            assert_eq!(
                super::SEMVER,
                format!("{}.{}.{}", base.0, base.1, base.2.saturating_add(offset))
            );
            assert_eq!(super::UPDATE_SEMVER, super::BASE_SEMVER);
        }
    }

    #[test]
    fn release_build_display_preserves_comparison_identity() {
        if option_env!("JCODE_RELEASE_BUILD").is_some() {
            assert!(super::VERSION.starts_with(&format!("v{} (", super::SEMVER)));
            assert_eq!(super::UPDATE_SEMVER, super::SEMVER);
        }
        assert_eq!(
            parse_release_semver("v1.0.0-preview.42").as_deref(),
            Some("1.0.0-preview.42")
        );
    }

    #[test]
    fn explicit_build_override_preserves_release_identity() {
        if let Some(expected) = option_env!("JCODE_BUILD_SEMVER").and_then(parse_release_semver) {
            assert_eq!(super::SEMVER, expected);
            assert_eq!(super::UPDATE_SEMVER, expected);
        }
    }

    #[test]
    fn runtime_release_semver_accepts_only_three_numeric_components() {
        assert_eq!(parse_release_semver("v1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(parse_release_semver(" 1.2.3 ").as_deref(), Some("1.2.3"));
        assert_eq!(
            parse_release_semver("v1.2.3-rc.1").as_deref(),
            Some("1.2.3-rc.1")
        );
        assert_eq!(parse_release_semver("1.2"), None);
        assert_eq!(parse_release_semver("1.2.3.4"), None);
        assert_eq!(parse_release_semver("1.2.beta"), None);
    }
}
