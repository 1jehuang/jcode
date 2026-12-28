//! Release ordering for `/model`, independent of provider routing and defaults.

use crate::provider::openrouter::{ModelTimestampIndex, model_created_timestamp_from_index};
use jcode_provider_core::model_id;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

/// Newest first. An undated successor sorts just before the dated generation
/// it supersedes. Its sort position is never shown as a real release date.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ReleaseRank(Reverse<u64>, usize);

pub(super) struct Release {
    pub(super) rank: ReleaseRank,
    pub(super) old: bool,
    created: Option<u64>,
}

impl Release {
    pub(super) fn created_date(&self) -> Option<String> {
        chrono::DateTime::from_timestamp(self.created? as i64, 0)
            .map(|dt| dt.format("%b %Y").to_string())
    }
}

pub(super) fn model_releases<'a>(
    names: &'a [String],
    timestamps: &ModelTimestampIndex,
) -> HashMap<&'a str, Release> {
    let now = super::remote_model_catalog_observed_at_unix_secs();
    let latest = super::RECOMMENDED_MODELS
        .iter()
        .filter_map(|name| model_created_timestamp_from_index(name, timestamps))
        .max()
        .or_else(|| timestamps.values().copied().max())
        .unwrap_or(now);
    let old_threshold = latest.saturating_sub(30 * 86400);
    let mut releases = HashMap::with_capacity(names.len());
    for name in names.iter().map(String::as_str) {
        let base = model_id::strip_long_context_suffix(name);
        let created = timestamps
            .get(name)
            .copied()
            .or_else(|| model_created_timestamp_from_index(base, timestamps))
            .or_else(|| snapshot_timestamp(base, now));
        // With no evidence either way, put the model between recent and old
        // releases rather than treating a missing timestamp as ancient.
        let rank = match created {
            Some(ts) => ReleaseRank(Reverse(ts), usize::MAX),
            None => ReleaseRank(Reverse(old_threshold), 0),
        };
        releases.insert(
            name,
            Release {
                rank,
                old: created.is_some_and(|ts| ts < old_threshold),
                created,
            },
        );
    }

    // Count distinct newer versions, not routes or variants. Version numbers
    // aren't comparable across families. Walk oldest to newest so a fresh
    // discovery can precede its predecessor even before the cache catches up.
    let mut families = HashMap::<_, BTreeMap<_, Vec<_>>>::new();
    for (&name, release) in &mut releases {
        if let Some((family, version)) = family_version(name) {
            families
                .entry(family)
                .or_default()
                .entry(version)
                .or_default()
                .push(release);
        }
    }
    for versions in families.into_values() {
        let newest = versions.len() - 1;
        let mut previous_date = 0u64;
        for (index, generation) in versions.into_values().enumerate() {
            let behind = newest - index;
            let anchor = if behind == 0 {
                previous_date.max(old_threshold)
            } else {
                previous_date
            };
            for release in generation {
                if let Some(ts) = release.created {
                    previous_date = previous_date.max(ts);
                } else {
                    release.rank = ReleaseRank(Reverse(anchor), behind);
                }
            }
        }
    }
    releases
}

/// Accept snapshot IDs ending in `-YYYYMMDD` or `-YYYY-MM-DD`, but not
/// arbitrary build numbers or invalid calendar dates.
fn snapshot_timestamp(model: &str, now: u64) -> Option<u64> {
    let (_, tail) = model.rsplit_once('-')?;
    let parsed = match tail.len() {
        8 => chrono::NaiveDate::parse_from_str(tail, "%Y%m%d"),
        2 => model
            .get(model.len().checked_sub(11)?..)?
            .strip_prefix('-')?
            .parse::<chrono::NaiveDate>(),
        _ => return None,
    };
    let Ok(date) = parsed else { return None };
    let Ok(ts) = u64::try_from(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp()) else {
        return None;
    };
    (1_577_836_800..=now.saturating_add(365 * 86400))
        .contains(&ts)
        .then_some(ts)
}

/// Compare `gpt-7.10`, `claude-opus-5-5`, `gemini-3.1-pro`, etc. within
/// their own family. Ignore parameter counts (`70b`) and dates as versions.
fn family_version(model: &str) -> Option<(&str, (u16, u16))> {
    fn version_component(part: &str) -> Option<u16> {
        match part.parse::<u16>() {
            Ok(n) if n < 1000 => Some(n),
            _ => None,
        }
    }

    let id = model_id::slash_base(model);
    let (family, version) = id.split_at(id.find(|c: char| c.is_ascii_digit())?);
    let mut parts = version.split(['.', '-', ':', '[']);
    let major = parts.next()?;
    let major = version_component(major.strip_suffix('o').unwrap_or(major))?;
    let minor = parts.next().and_then(version_component).unwrap_or(0);
    (!family.is_empty()).then_some((family, (major, minor)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_generation_precedes_its_dated_predecessor_without_claiming_a_date() {
        let names = [
            "claude-opus-8-9[1m]",
            "claude-opus-8-10",
            "custom",
            "archive",
        ]
        .map(String::from);
        let timestamps = ModelTimestampIndex::from([
            ("anthropic/claude-opus-8.9".into(), 1_735_689_600),
            ("archive".into(), 1_700_000_000),
        ]);
        let releases = model_releases(&names, &timestamps);
        let previous = &releases["claude-opus-8-9[1m]"];
        let latest = &releases["claude-opus-8-10"];
        assert_eq!(previous.created_date().as_deref(), Some("Jan 2025"));
        assert_eq!(latest.created_date(), None);
        assert!(latest.rank < previous.rank);
        assert!(previous.rank < releases["custom"].rank);
        assert!(releases["custom"].rank < releases["archive"].rank);
        assert!(releases["archive"].old);
    }

    #[test]
    fn offline_versions_count_generations_not_variants_or_parameter_sizes() {
        let names = [
            "gemini-4.1-pro",
            "gemini-4.1-flash",
            "gemini-3-pro",
            "vendor/atlas-9",
            "vendor/atlas-8",
            "local-70b",
            "local-8b",
        ]
        .map(String::from);
        let releases = model_releases(&names, &ModelTimestampIndex::new());
        let rank = |id: &str| releases[id].rank;
        assert_eq!(rank("gemini-4.1-pro"), rank("gemini-4.1-flash"));
        assert_eq!(rank("gemini-4.1-pro"), rank("vendor/atlas-9"));
        assert_eq!(rank("gemini-3-pro"), rank("vendor/atlas-8"));
        assert!(rank("gemini-4.1-pro") < rank("gemini-3-pro"));
        assert_eq!(rank("local-70b"), rank("local-8b"));
    }

    #[test]
    fn snapshot_dates_are_validated_and_catalog_metadata_takes_priority() {
        let now = 1_735_689_600;
        for id in ["test-20250101", "test-2025-01-01"] {
            assert_eq!(snapshot_timestamp(id, now), Some(now));
        }
        for id in [
            "test-20250229",
            "test-2025-13-01",
            "test-99999999",
            "test-20990101",
            "test-7.10",
        ] {
            assert_eq!(snapshot_timestamp(id, now), None, "{id}");
        }
        let names = ["test-20250101", "test-2024-12-31"].map(String::from);
        let timestamps = ModelTimestampIndex::from([("test-20250101".into(), 1_700_000_000)]);
        let releases = model_releases(&names, &timestamps);
        assert!(releases["test-2024-12-31"].rank < releases["test-20250101"].rank);
    }
}
