//! Display-only limits for the gap before a local daemon's first usage reply.
//! Serverless and local daemons use different sockets. Never import these
//! hints into the daemon mirror, account routing, or credential status.

use super::{Inventory, cached_inventory};
use crate::auth::account_pool::OAuthLogin;
use crate::protocol::{AccountUsageSnapshot as Report, AccountUsageWindow as Window};
use crate::usage::AccountUsageSnapshot;
use anyhow::{Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct Snapshot {
    saved_at: DateTime<Utc>,
    accounts: HashMap<String, Windows>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Windows {
    primary: Option<Window>,
    secondary: Option<Window>,
    additional: Vec<Window>,
}

// A label can be reused after /login. Match the saved login as well, without
// writing either the account label or the email to disk.
fn key(provider: &str, label: &str, email: Option<&str>) -> Option<String> {
    let email = email?.trim();
    if label.is_empty() || email.is_empty() {
        return None;
    }
    Some(hex::encode(Sha256::digest(format!(
        "{provider}\0{label}\0{}",
        email.to_ascii_lowercase()
    ))))
}

fn path() -> Option<PathBuf> {
    // Only the shared daemon and the CLI's own serverless daemons use
    // this machine's account inventory. Never share with SSH or custom sockets.
    let socket = crate::server::socket_path();
    if crate::tui::is_ssh_remote()
        || (socket
            != Path::new(&format!(
                "/tmp/jcode-serverless-{}.sock",
                std::process::id()
            ))
            && !crate::server::is_shared_socket(&socket)
            && !crate::serverless_client::daemon_pool::selected(&socket))
    {
        return None;
    }
    let Ok(home) = crate::storage::jcode_dir() else {
        return None;
    };
    Some(home.join("startup_limits.json"))
}

impl Snapshot {
    fn capture(anthropic: &[Report], openai: &[Report]) -> Self {
        let mut accounts = HashMap::new();
        for (provider, reports) in [("claude", anthropic), ("openai", openai)] {
            for report in reports.iter().filter(|report| report.error.is_none()) {
                let Some(key) = key(provider, &report.label, report.email.as_deref()) else {
                    continue;
                };
                // A legacy reset is attributable only for a single window.
                let legacy = (report.five_hour_ratio.is_some() != report.seven_day_ratio.is_some())
                    .then_some(report.resets_at.as_ref())
                    .flatten();
                let window = |label: &Option<String>,
                              ratio: Option<f32>,
                              reset: &Option<String>,
                              default: &str| {
                    Some(Window {
                        label: label.clone().unwrap_or_else(|| default.into()),
                        usage_ratio: ratio?,
                        resets_at: reset.as_ref().or(legacy).cloned(),
                    })
                };
                accounts.insert(
                    key,
                    Windows {
                        primary: window(
                            &report.primary_label,
                            report.five_hour_ratio,
                            &report.five_hour_resets_at,
                            "5h",
                        ),
                        secondary: window(
                            &report.secondary_label,
                            report.seven_day_ratio,
                            &report.seven_day_resets_at,
                            "7d",
                        ),
                        additional: report.additional_windows.clone(),
                    },
                );
            }
        }
        Self {
            saved_at: Utc::now(),
            accounts,
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        // Clients poll every 30s, often receiving the very same windows.
        // Don't fsync a new file per client and poll just to bump its age.
        if let Ok(previous) = Self::read(path) {
            if previous.accounts == self.accounts
                && (TimeDelta::zero()..TimeDelta::minutes(5))
                    .contains(&(self.saved_at - previous.saved_at))
            {
                return Ok(());
            }
        } else if self.accounts.is_empty() {
            return Ok(());
        }
        let json = serde_json::to_string(self)?;
        ensure!(json.len() as u64 <= MAX_BYTES, "oversized limits cache");
        crate::storage::write_text_secret(path, &json)
    }

    fn read(path: &Path) -> Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            libc::O_NOFOLLOW | libc::O_NONBLOCK,
        );
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_BYTES,
            "invalid limits cache"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                metadata.uid() == jcode_sys::geteuid() && metadata.mode() & 0o077 == 0,
                "insecure limits cache"
            );
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_BYTES, "oversized limits cache");
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn for_login(&self, login: &OAuthLogin, now: DateTime<Utc>) -> Option<AccountUsageSnapshot> {
        let windows =
            self.accounts
                .get(&key(login.provider, &login.label, login.email.as_deref())?)?;
        let age = now - self.saved_at;
        if age < TimeDelta::zero() || age > TimeDelta::hours(24) {
            return None;
        }
        let valid = |window: &Window| {
            (0.0..=1.0).contains(&window.usage_ratio)
                && match window.resets_at.as_deref() {
                    Some(reset) => DateTime::parse_from_rfc3339(reset).is_ok_and(|at| at > now),
                    None => age <= TimeDelta::minutes(15),
                }
        };
        let primary = windows.primary.as_ref().filter(|w| valid(w));
        let secondary = windows.secondary.as_ref().filter(|w| valid(w));
        let additional_windows: Vec<_> = windows
            .additional
            .iter()
            .filter(|w| valid(w))
            .cloned()
            .collect();
        if primary.is_none() && secondary.is_none() && additional_windows.is_empty() {
            return None;
        }
        Some(AccountUsageSnapshot {
            label: login.label.clone(),
            email: login.email.clone(),
            primary_label: primary.map(|w| w.label.clone()),
            five_hour_ratio: primary.map(|w| w.usage_ratio),
            five_hour_resets_at: primary.and_then(|w| w.resets_at.clone()),
            secondary_label: secondary.map(|w| w.label.clone()),
            seven_day_ratio: secondary.map(|w| w.usage_ratio),
            seven_day_resets_at: secondary.and_then(|w| w.resets_at.clone()),
            additional_windows,
            resets_at: None,
            exhausted: false,
            extra_usage_enabled: false,
            error: None,
        })
    }
}

pub(in crate::tui) fn remember(anthropic: &[Report], openai: &[Report]) {
    if crate::tui::is_ssh_remote() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let snapshot = Snapshot::capture(anthropic, openai);
    runtime.spawn_blocking(move || {
        if let Some(path) = path()
            && let Err(error) = snapshot.save(&path)
        {
            crate::logging::debug(&format!("Could not save startup limits: {error}"));
        }
    });
}

/// Called only on the inventory worker. The render path only reads memory.
pub(super) fn load(logins: &[OAuthLogin]) -> Vec<(&'static str, AccountUsageSnapshot)> {
    if crate::usage::remote_account_usage_received() {
        return Vec::new();
    }
    let Some(path) = path() else {
        return Vec::new();
    };
    let Ok(snapshot) = Snapshot::read(&path) else {
        return Vec::new();
    };
    let now = Utc::now();
    logins
        .iter()
        .filter_map(|login| Some((login.provider, snapshot.for_login(login, now)?)))
        .collect()
}

impl Inventory {
    pub(super) fn pending_limits(
        &self,
        provider: &str,
        label: &str,
    ) -> Option<&crate::usage::AccountUsageSnapshot> {
        // A live reply wins immediately, even if it removed this account or
        // arrived while the inventory worker was reading the previous launch.
        if self.startup_limits.is_empty() || crate::usage::remote_account_usage_received() {
            return None;
        }
        self.startup_limits
            .iter()
            .find_map(|(kind, usage)| (*kind == provider && usage.label == label).then_some(usage))
    }
}

/// Overview uses the same saved-login match as the account header, but only
/// for the session-bound account, never the machine's default login.
pub(in crate::tui) fn for_overview(
    provider: &str,
    label: &str,
    session_email: Option<&str>,
) -> Option<crate::usage::AccountUsageSnapshot> {
    if crate::tui::is_ssh_remote() || crate::usage::remote_account_usage_received() {
        return None;
    }
    let inventory = cached_inventory();
    if inventory
        .expired
        .iter()
        .any(|(kind, name)| *kind == provider && name == label)
    {
        return None;
    }
    let limits = inventory.pending_limits(provider, label)?;
    if let Some(email) = session_email.filter(|s| !s.trim().is_empty())
        && !limits
            .email
            .as_deref()?
            .trim()
            .eq_ignore_ascii_case(email.trim())
    {
        return None;
    }
    Some(limits.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        serde_json::from_value(serde_json::json!({
            "label": "personal-account", "email": "alice@example.test", "exhausted": false,
            "primary_label": "5h", "five_hour_ratio": 0.25,
            "secondary_label": "Weekly", "seven_day_ratio": 0.5,
            "seven_day_resets_at": "2099-01-01T00:00:00Z",
            "additional_windows": [{"label": "Extra", "usage_ratio": 0.75}]
        }))
        .unwrap()
    }

    fn login() -> OAuthLogin {
        OAuthLogin {
            provider: "claude",
            label: "personal-account".into(),
            email: Some("Alice@example.test".into()),
            active: false,
        }
    }

    #[test]
    fn saved_windows_are_private_and_match_the_same_login_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("limits.json");
        let mut failed = report();
        failed.error = Some("private diagnostic".into());
        let snapshot = Snapshot::capture(&[report()], &[failed]);
        snapshot.save(&path).unwrap();
        let json = std::fs::read_to_string(&path).unwrap();
        for private in [
            "personal-account",
            "alice@example.test",
            "private diagnostic",
        ] {
            assert!(!json.contains(private));
        }
        let snapshot = Snapshot::read(&path).unwrap();
        let now = snapshot.saved_at;
        let good = snapshot.for_login(&login(), now).unwrap();
        assert_eq!(good.five_hour_ratio, Some(0.25));
        assert_eq!(good.additional_windows, report().additional_windows);
        for other in [
            OAuthLogin {
                provider: "openai",
                ..login()
            },
            OAuthLogin {
                label: "other".into(),
                ..login()
            },
            OAuthLogin {
                email: Some("other@example.test".into()),
                ..login()
            },
            OAuthLogin {
                email: None,
                ..login()
            },
        ] {
            assert!(snapshot.for_login(&other, now).is_none());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(Snapshot::read(&path).is_err());
        }
    }

    #[test]
    fn reset_and_age_checks_drop_only_unusable_windows() {
        let mut row = report();
        row.five_hour_resets_at = Some("2000-01-01T00:00:00Z".into());
        row.additional_windows.push(Window {
            label: "invalid".into(),
            usage_ratio: 1.5,
            resets_at: None,
        });
        let snapshot = Snapshot::capture(&[row], &[]);
        let now = snapshot.saved_at;
        let cached = snapshot.for_login(&login(), now).unwrap();
        assert!(cached.five_hour_ratio.is_none());
        assert_eq!(cached.seven_day_ratio, Some(0.5));
        assert_eq!(cached.additional_windows.len(), 1);
        let later = snapshot
            .for_login(&login(), now + TimeDelta::hours(1))
            .unwrap();
        assert_eq!(later.seven_day_ratio, Some(0.5));
        assert!(later.additional_windows.is_empty());
        for invalid in [now - TimeDelta::seconds(1), now + TimeDelta::hours(25)] {
            assert!(snapshot.for_login(&login(), invalid).is_none());
        }
    }
}
