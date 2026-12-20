//! Parse each release once for its label and color. Metadata must be valid,
//! but never influences freshness or ordering.
use super::*;
use ratatui::style::Color;
use semver::Version;

fn parse(raw: &str) -> Option<(&str, Version)> {
    let raw = raw.trim();
    let value = raw.strip_prefix('v').unwrap_or(raw);
    let Ok(mut version) = Version::parse(value) else {
        // Legacy gateways send a revision hash here, not a release number.
        // Treat it as unknown, never as evidence that a client is behind.
        return None;
    };
    version.build = semver::BuildMetadata::EMPTY;
    Some((
        value.split_once('+').map_or(value, |(core, _)| core),
        version,
    ))
}

pub(crate) fn semver_label(raw: &str) -> Option<&str> {
    parse(raw).map(|(label, _)| label)
}

/// Fallback for sessions with no baseline at the time of submission.
pub(crate) fn newest_baseline(snap: &GatewayStatusSnapshot) -> Option<&str> {
    snap.session_usage
        .iter()
        .filter_map(|u| u.stable_version_at_use.as_deref())
        .max_by_key(|v| parse(v).map(|(_, version)| version))
}

fn freshness(version: &Version, stable: &Version) -> Color {
    if !stable.pre.is_empty() {
        return MUTED;
    }
    // Green when at or ahead of the latest release at the time, then yellow,
    // orange, red as the client falls further behind.
    if version.cmp_precedence(stable) != std::cmp::Ordering::Less {
        return GOOD;
    }
    let minors_behind = if version.major < stable.major {
        u64::MAX
    } else {
        stable.minor.saturating_sub(version.minor)
    };
    match minors_behind {
        0 => WARN,
        1 => ratatui::style::Color::Rgb(255, 150, 90),
        _ => BAD,
    }
}

pub(super) fn pair(
    runtime: Option<&str>,
    client: Option<&str>,
    baseline: Option<&str>,
    width: usize,
) -> (String, [Color; 2]) {
    let stable = baseline.and_then(parse);
    let [runtime, client] = [runtime, client].map(|raw| raw.and_then(parse));
    let colors = [&runtime, &client].map(|v| match (v, &stable) {
        (Some((_, version)), Some((_, base))) => freshness(version, base),
        _ => MUTED,
    });
    let r = runtime.map_or("-", |(label, _)| label);
    let c = client.map_or("-", |(label, _)| label);
    let budget = width.saturating_sub(1);
    let left = budget
        .saturating_sub(c.width().min(budget / 2))
        .min(r.width());
    (
        format!("{}/{}", clip_str(r, left), clip_str(c, budget - left)),
        colors,
    )
}

#[test]
fn freshness_uses_release_at_acceptance_not_lexical_order_or_build_metadata() {
    for (version, color) in [
        ("1.10.0+build", GOOD),
        ("1.10.1", GOOD),
        ("1.9.3", ratatui::style::Color::Rgb(255, 150, 90)),
        ("1.8.0", BAD),
        ("0.99.0", BAD),
        ("1.11.0-dev", GOOD),
        ("1.10.0-rc.1", WARN),
        ("012345abc", MUTED),
    ] {
        assert_eq!(
            pair(Some(version), None, Some("1.10.0"), 19).1,
            [color, MUTED]
        );
    }
    assert_eq!(pair(Some("1.0.0"), None, None, 19).1, [MUTED; 2]);
}

#[test]
fn paired_versions_keep_order_and_unknowns() {
    let version_pair = |r, c, w| pair(r, c, None, w).0;
    assert_eq!(
        version_pair(Some("v1.4.0"), Some("v1.5.0"), 19),
        "1.4.0/1.5.0"
    );
    assert_eq!(version_pair(None, Some("1.5.0"), 19), "-/1.5.0");
    assert_eq!(version_pair(Some("ba4233477"), None, 19), "-/-");
    assert_eq!(version_pair(None, None, 19), "-/-");
    assert_eq!(
        version_pair(Some("1.5.0-preview.12"), Some("1.4.0"), 12),
        "1.5.0…/1.4.0"
    );
}

#[test]
fn baseline_uses_the_last_tie_without_sorting_by_build() {
    let mut raw = demo_snapshot();
    let usage = raw.session_usage[0].clone();
    raw.session_usage = ["v1.10.0+z", "1.9.0", "1.10.0+a", "2.0.0+bad!"]
        .map(|s| {
            let mut row = usage.clone();
            row.stable_version_at_use = Some(s.to_owned());
            row
        })
        .into();
    assert_eq!(newest_baseline(&raw), Some("1.10.0+a"));
    assert_eq!(
        pair(Some("v1.0.0+rev"), Some("1.11.0"), Some("1.10.0+build"), 22),
        ("1.0.0/1.11.0".to_string(), [BAD, GOOD])
    );
}
