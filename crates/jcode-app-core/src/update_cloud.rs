//! Cloud may tell us a *protocol number*, never an update source. Prove both
//! the running installation and its replacement against published release bytes.
//! A release flag, commit hash or a clean Git tree alone isn't provenance.
use super::update_dev_guard::is_inside_git_repo;
use super::*;
use crate::config::{Config, UpdateChannel};
use anyhow::ensure;

#[path = "update_cloud_assets.rs"]
mod assets;
use assets::Digests;

/// Private local evidence for the idle reload, not a wire type or a pointer
/// to whichever executable is newest by mtime.
#[derive(Clone, Debug)]
pub struct Staged {
    pub version: String,
    pub path: PathBuf,
    pub protocol: u16,
    files: Digests,
    shared: bool,
}

impl Staged {
    /// Blocking I/O. Recheck the actual bytes and channel selections after
    /// waiting for the last live relay, before committing to process reload.
    pub fn verified(&self) -> bool {
        enabled_channel(&self.version).is_some()
            && update_metadata::metadata_path().is_ok_and(|path| regular(&path))
            && UpdateMetadata::load().is_ok_and(|meta| {
                meta.installed_version.as_deref() == Some(&self.version)
                    && meta.installed_from.as_deref() == Some(&official_source(&self.version))
            })
            && Layout::load().is_ok_and(|l| self.matches(&l))
    }
    fn matches(&self, layout: &Layout) -> bool {
        self.path == layout.binary(&self.version)
            && layout.tracks(&self.version, Some(&self.files), None) == Some(self.shared)
    }
}

// Serialize channel publication across processes and update entry points.
// The advisory lock is released by the OS even on interrupted downloads.
pub(crate) fn install_lock(builds: &Path) -> Result<fs::File> {
    let lock = fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(builds.join(".install.lock"))?;
    lock.try_lock().context("Another update is in progress")?;
    Ok(lock)
}

fn on_channel(tag: &str, channel: UpdateChannel) -> bool {
    match channel {
        UpdateChannel::Stable => tag.starts_with('v') && update_stable::is_stable_tag(tag),
        UpdateChannel::Preview => update_preview::semver_preview_version(tag).is_some(),
        UpdateChannel::Main => false, // source tracking is not a verified distribution
    }
}

fn enabled_channel(tag: &str) -> Option<UpdateChannel> {
    if !should_auto_update()
        || jcode_build_meta::GIT_DIRTY == "1"
        || running_on_termux()
        || build::is_selfdev_test_session()
        || jcode_selfdev_types::client_selfdev_requested()
        || get_asset_name() == "jcode-unknown"
        || [
            "JCODE_NO_AUTO_UPDATE",
            "JCODE_CLOUD_NO_UPDATE",
            "JCODE_VERSION",
            "JCODE_SELFDEV",
            "JCODE_RELEASE_METADATA_BASE",
            UPDATE_RELEASE_URL_OVERRIDE_ENV,
        ]
        .iter()
        .any(|key| jcode_env::var_os(key).is_some())
    {
        return None;
    }
    let Ok(config) = Config::load_strict() else {
        crate::logging::warn("Automatic Cloud upgrade disabled: invalid configuration");
        return None;
    };
    let features = config.features;
    let channel = features.update_channel;
    let consistent = ["JCODE_CHANNEL", "JCODE_UPDATE_CHANNEL"].iter().all(|key| {
        jcode_env::var_os(key)
            .is_none_or(|v| v.to_str().and_then(UpdateChannel::parse) == Some(channel))
    });
    (features.check_updates && consistent && on_channel(tag, channel)).then_some(channel)
}

fn official_source(tag: &str) -> String {
    assets::asset_url(tag, &assets::asset_name(tag))
}

// The installer can advance all channels without rewriting this advisory
// cache. Accept only an older official release on the same channel, never a
// divergent selection, unverified source or a newer version left by a pin.
fn metadata_allows(metadata: &UpdateMetadata, current: &str, channel: UpdateChannel) -> bool {
    if metadata.rate_limited_backoff_remaining().is_some() {
        return false;
    }
    let Some(tag) = metadata.installed_version.as_deref() else {
        return metadata.installed_from.is_none();
    };
    on_channel(tag, channel)
        && (tag == current || version_is_newer(current, tag))
        && metadata
            .installed_from
            .as_ref()
            .is_none_or(|source| *source == official_source(tag))
}

fn candidate(
    releases: Vec<update_stable::ListedRelease>,
    current: &str,
    channel: UpdateChannel,
) -> Option<String> {
    if !on_channel(current, channel) {
        return None;
    }
    let mut best = current.to_owned();
    for entry in releases {
        let release = entry.release;
        let tag = &release.tag_name;
        if entry.draft
            || entry.prerelease != (channel == UpdateChannel::Preview)
            || release._published_at.as_ref().is_none_or(|s| s.is_empty())
            || !on_channel(tag, channel)
            || !version_is_newer(tag, &best)
        {
            continue;
        }
        let present = |name: &str| {
            release.assets.iter().any(|a| {
                a.name == name
                    && a._size > 0
                    && a.browser_download_url == assets::asset_url(tag, name)
            })
        };
        if present("SHA256SUMS") && present(&assets::asset_name(tag)) {
            best = release.tag_name;
        }
    }
    (best != current).then_some(best)
}

#[derive(PartialEq, Eq)]
struct Layout {
    builds: PathBuf,
    launcher: PathBuf,
}

fn missing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}
fn regular(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_file())
}
fn has_digest(path: &Path, digest: &str) -> bool {
    regular(path)
        && fs::File::open(path).is_ok_and(|file| {
            assets::digest(file, std::io::sink()).is_ok_and(|actual| actual == digest)
        })
}
fn exact_files(dir: &Path, files: &Digests) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| entries.count() == files.len())
        && files
            .iter()
            .all(|(name, hash)| has_digest(&dir.join(name), hash))
}

impl Layout {
    fn load() -> Result<Self> {
        let mut launcher = build::launcher_binary_path()?;
        // Session launches export the default JCODE_HOME explicitly. The
        // official Unix installer still publishes the launcher in ~/.local/bin.
        // Never fall back from a custom directory, pin or sandbox.
        if cfg!(unix)
            && missing(&launcher)
            && jcode_env::var_os("JCODE_INSTALL_DIR").is_none()
            && let Some(home) = jcode_env::home_dir()
            && jcode_env::var_os("JCODE_HOME").is_some_and(|h| Path::new(&h) == home.join(".jcode"))
        {
            launcher = home.join(".local/bin").join(build::binary_name());
        }
        Ok(Self {
            builds: jcode_build_support::builds_dir_path()?,
            launcher,
        })
    }
    fn binary(&self, tag: &str) -> PathBuf {
        self.builds
            .join("versions")
            .join(tag.trim_start_matches('v'))
            .join(build::binary_name())
    }
    /// Unmanaged, modified or pinned layouts return None. Some(shared) says
    /// whether an existing managed shared-server should advance as well.
    fn tracks(&self, tag: &str, files: Option<&Digests>, running: Option<&Path>) -> Option<bool> {
        self.tracks_layout(tag, files, running, cfg!(windows))
    }

    fn tracks_layout(
        &self,
        tag: &str,
        files: Option<&Digests>,
        running: Option<&Path>,
        copies: bool,
    ) -> Option<bool> {
        let version = tag.strip_prefix('v')?;
        let binary = self.binary(tag);
        let dir = binary.parent()?;
        let channel = |name: &str| self.builds.join(name).join(build::binary_name());
        let marker = |name: &str| self.builds.join(format!("{name}-version"));
        let shared = !missing(&channel("shared-server")) || !missing(&marker("shared-server"));
        if !regular(&binary)
            || !self.builds.is_absolute()
            || self.builds.is_symlink()
            || dir.parent()?.is_symlink()
            || dir.is_symlink()
            || is_inside_git_repo(&binary)
            || is_inside_git_repo(&self.launcher)
        {
            return None;
        }
        let copy_matches = |path: &Path| {
            regular(path)
                && files.is_none_or(|f| {
                    f.get(build::binary_name())
                        .is_some_and(|h| has_digest(path, h))
                })
        };
        let running_copy = |path: &Path| {
            path.canonicalize()
                .is_ok_and(|p| running == Some(p.as_path()))
        };
        let mut matched = running.is_none();
        for name in ["stable", "current", "shared-server"] {
            if name == "shared-server" && !shared {
                continue;
            }
            let path = channel(name);
            let stamp = marker(name);
            if !regular(&stamp)
                || !fs::read_to_string(stamp).is_ok_and(|v| v.trim() == version)
                || path.parent()?.is_symlink()
                || is_inside_git_repo(&path)
            {
                return None;
            }
            if copies {
                if !copy_matches(&path) {
                    return None;
                }
                matched |= running_copy(&path);
            } else if !fs::read_link(path).is_ok_and(|dest| dest == binary) {
                return None;
            }
        }
        if copies {
            if !copy_matches(&self.launcher) {
                return None;
            }
            matched |= running_copy(&self.launcher) || running_copy(&binary);
        } else {
            if !fs::read_link(&self.launcher)
                .is_ok_and(|link| link == channel("stable") || link == channel("current"))
            {
                return None;
            }
            matched |= running == Some(build::resolve_binary_payload(&binary).as_path());
        }
        if !matched || files.is_some_and(|f| !exact_files(dir, f)) {
            return None;
        }
        Some(shared)
    }
}

/// Check the *actual* verified executable, not the release tag, before changing
/// a single channel. The machine probe exits before the CLI reads any settings.
fn probe(path: &Path) -> Result<u16> {
    let mut command = std::process::Command::new(path);
    command.arg("--print-cloud-protocol").env_clear();
    #[cfg(unix)]
    command.env("PATH", "/usr/bin:/bin");
    #[cfg(windows)]
    if let Some(root) = jcode_env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    let result = command
        .current_dir(path.parent().context("Missing staging directory")?)
        .output()?;
    ensure!(
        result.status.success(),
        "Release did not report a Cloud protocol"
    );
    let text = std::str::from_utf8(&result.stdout)?.trim();
    let protocol = text.parse::<u16>()?;
    ensure!(
        protocol > 0 && protocol.to_string() == text,
        "Invalid Cloud protocol"
    );
    Ok(protocol)
}

pub async fn stage_cloud_protocol_update(minimum: u16) -> Result<Option<Staged>> {
    tokio::task::spawn_blocking(move || stage(minimum)).await?
}

fn stage(minimum: u16) -> Result<Option<Staged>> {
    if minimum <= CONNECTION_PROTOCOL {
        return Ok(None);
    }
    let current = format!("v{}", current_update_semver());
    let Some(channel) = enabled_channel(&current) else {
        return Ok(None);
    };
    let layout = Layout::load()?;
    let running = std::env::current_exe()?.canonicalize()?;
    let Some(shared) = layout.tracks(&current, None, Some(&running)) else {
        return Ok(None);
    };
    let meta = update_metadata::metadata_path()?;
    if !missing(&meta) && !regular(&meta) {
        return Ok(None);
    }
    let mut metadata = UpdateMetadata::load()?;
    if !metadata_allows(&metadata, &current, channel) {
        return Ok(None);
    }
    let client = assets::client()?;
    let Some(version) = candidate(assets::releases(&client)?, &current, channel) else {
        return Ok(None);
    };
    let path = layout.binary(&version);
    let dest = path.parent().context("Invalid version directory")?;
    if !missing(dest) {
        return Ok(None);
    }
    let installed = assets::official_files(&client, &current, None)?;
    let unchanged = || layout.tracks(&current, Some(&installed), Some(&running)) == Some(shared);
    if !unchanged() {
        return Ok(None);
    }
    let _lock = install_lock(&layout.builds)?;
    if !missing(dest) || layout.tracks(&current, None, Some(&running)) != Some(shared) {
        return Ok(None);
    }
    let temp = tempfile::tempdir_in(layout.builds.join("versions"))?;
    let files = assets::official_files(&client, &version, Some(temp.path()))?;
    ensure!(
        exact_files(temp.path(), &files),
        "Staged release files changed"
    );
    let protocol = probe(&temp.path().join(build::binary_name()))?;
    // Slow downloads can outlive a user update, channel change or local edit.
    if protocol < minimum
        || !crate::serverless_client::protocol_still_required(&client, minimum)?
        || !unchanged()
        || enabled_channel(&current) != Some(channel)
        || layout != Layout::load()?
        || !missing(dest)
        || (!missing(&meta) && !regular(&meta))
        || UpdateMetadata::load()? != metadata
        || !exact_files(temp.path(), &files)
        || layout.tracks(&current, None, Some(&running)) != Some(shared)
    {
        return Ok(None);
    }
    fs::rename(temp.path(), dest)?;
    let number = &version[1..];
    if shared {
        build::update_shared_server_symlink(number)?;
    }
    build::update_stable_symlink(number)?;
    build::update_current_symlink(number)?;
    if cfg!(windows) {
        build::update_launcher_symlink_to_current()?;
    }
    metadata.installed_version = Some(version.clone());
    metadata.installed_from = Some(official_source(&version));
    metadata.last_check = SystemTime::now();
    metadata.save()?;
    Ok(Some(Staged {
        version,
        path,
        files,
        shared,
        protocol,
    }))
}

#[cfg(test)]
#[path = "update_cloud_tests.rs"]
mod tests;
