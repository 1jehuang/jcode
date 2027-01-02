use jcode_message_types::cache::WireInput;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

#[derive(Debug, Clone)]
struct ProviderInputSnapshot {
    request_hash: u64,
    item_hashes: Vec<u64>,
    item_hashes_hash: u64,
    system_hash: Option<u64>,
    tools_hash: Option<u64>,
    captured_at: Instant,
}

static PROVIDER_INPUT_BASELINES: LazyLock<Mutex<HashMap<String, ProviderInputSnapshot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Baselines are keyed per session and hold one hash per message, but nothing
/// removes them when a session closes. A long-lived server therefore grew
/// this map without bound. Baselines only matter for cache-hit diagnostics on
/// the next request, so drop any that are older than the longest provider
/// prompt-cache TTL, and only scan once the map is large enough to matter.
const BASELINE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(2 * 60 * 60);
const BASELINE_PRUNE_THRESHOLD: usize = 64;

fn prune_stale_baselines(baselines: &mut HashMap<String, ProviderInputSnapshot>) {
    if baselines.len() < BASELINE_PRUNE_THRESHOLD {
        return;
    }
    baselines.retain(|_, snapshot| snapshot.captured_at.elapsed() < BASELINE_MAX_AGE);
}

pub fn stable_hash_str(value: &str) -> u64 {
    stable_hash_bytes(value.as_bytes())
}

fn stable_hash_bytes(value: &[u8]) -> u64 {
    hash_prefix(&Sha256::digest(value))
}

fn hash_prefix(digest: &[u8]) -> u64 {
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(bytes)
}

/// Index of the pool entry pinned to a session. Zero for no session or an empty pool.
pub fn pool_index(session: Option<&str>, len: usize) -> usize {
    match session {
        Some(id) if !id.is_empty() && len > 0 => (stable_hash_str(id) % len as u64) as usize,
        _ => 0,
    }
}

pub fn stable_hash_json<T: Serialize + ?Sized>(value: &T) -> u64 {
    stable_json_fingerprint(value).0
}

/// Hash and byte length of the same compact JSON encoding. Keep the historical
/// empty-string hash/zero length on serialization failure, including serializers
/// that write a prefix before returning an error.
fn stable_json_fingerprint<T: Serialize + ?Sized>(value: &T) -> (u64, usize) {
    let encoded = serde_json::to_vec(value).unwrap_or_default();
    (stable_hash_bytes(&encoded), encoded.len())
}

/// Each item's compact encoding is also exactly its contribution to the array
/// encoding. Reuse those bytes rather than serializing the complete input again.
/// Only one item's scratch buffer is retained for the duration of this call.
fn item_fingerprints(items: &[Value]) -> (Vec<u64>, u64) {
    let mut hashes = Vec::with_capacity(items.len());
    let mut encoded = Vec::new();
    let mut aggregate = Sha256::new();
    let mut valid = true;
    aggregate.update(b"[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            aggregate.update(b",");
        }
        encoded.clear();
        if serde_json::to_writer(&mut encoded, item).is_err() {
            // Value-to-Vec serialization normally cannot fail. Preserve the
            // existing per-item and whole-array failure fallback if it does.
            encoded.clear();
            valid = false;
        }
        hashes.push(stable_hash_bytes(&encoded));
        aggregate.update(&encoded);
    }
    aggregate.update(b"]");
    let input_hash = if valid {
        hash_prefix(&aggregate.finalize())
    } else {
        stable_hash_str("")
    };
    (hashes, input_hash)
}

#[derive(Debug, PartialEq, Eq)]
struct CanonicalFingerprints {
    request: (u64, usize),
    items: (Vec<u64>, u64),
    system: Option<(u64, usize)>,
    tools: Option<(u64, usize)>,
}

/// Provider payloads normally contain the supplied components as top-level
/// fields. Encode those fields directly into the request buffer and fingerprint
/// their byte ranges, instead of walking and escaping the same content again.
/// Equality, rather than field names or pointer identity, also handles cloned
/// components and providers with different request schemas. Nothing survives
/// this call except hashes and lengths.
fn canonical_fingerprints(
    payload: &Value,
    items: &[Value],
    system: Option<&Value>,
    tools: Option<&Value>,
) -> CanonicalFingerprints {
    payload
        .as_object()
        .and_then(|object| {
            object_fingerprints(
                object.iter().map(|(key, value)| (key.as_str(), value)),
                items,
                system,
                tools,
            )
        })
        .unwrap_or_else(|| CanonicalFingerprints {
            request: stable_json_fingerprint(payload),
            items: item_fingerprints(items),
            system: system.map(stable_json_fingerprint),
            tools: tools.map(stable_json_fingerprint),
        })
}

fn object_fingerprints<'a>(
    fields: impl IntoIterator<Item = (&'a str, &'a Value)>,
    items: &[Value],
    system: Option<&Value>,
    tools: Option<&Value>,
) -> Option<CanonicalFingerprints> {
    let mut encoded = Vec::new();
    let mut item_result = None;
    let mut system_result = None;
    let mut tools_result = None;
    encoded.push(b'{');
    for (index, (key, value)) in fields.into_iter().enumerate() {
        if index > 0 {
            encoded.push(b',');
        }
        if let Err(error) = serde_json::to_writer(&mut encoded, key) {
            jcode_logging::debug(&format!("Cannot fingerprint request key: {error}"));
            return None;
        }
        encoded.push(b':');
        let start = encoded.len();
        if item_result.is_none()
            && value
                .as_array()
                .is_some_and(|array| std::ptr::eq(array.as_slice(), items) || array == items)
        {
            let mut hashes = Vec::with_capacity(items.len());
            encoded.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    encoded.push(b',');
                }
                let item_start = encoded.len();
                if let Err(error) = serde_json::to_writer(&mut encoded, item) {
                    jcode_logging::debug(&format!("Cannot fingerprint request item: {error}"));
                    return None;
                }
                hashes.push(stable_hash_bytes(&encoded[item_start..]));
            }
            encoded.push(b']');
            item_result = Some((hashes, stable_hash_bytes(&encoded[start..])));
        } else if let Err(error) = serde_json::to_writer(&mut encoded, value) {
            jcode_logging::debug(&format!("Cannot fingerprint request field: {error}"));
            return None;
        }
        let matches_system = system_result.is_none()
            && system.is_some_and(|system| std::ptr::eq(system, value) || system == value);
        let matches_tools = tools_result.is_none()
            && tools.is_some_and(|tools| std::ptr::eq(tools, value) || tools == value);
        if matches_system || matches_tools {
            let fingerprint = (stable_hash_bytes(&encoded[start..]), encoded.len() - start);
            if matches_system {
                system_result = Some(fingerprint);
            }
            if matches_tools {
                tools_result = Some(fingerprint);
            }
        }
    }
    encoded.push(b'}');
    Some(CanonicalFingerprints {
        request: (stable_hash_bytes(&encoded), encoded.len()),
        items: item_result.unwrap_or_else(|| item_fingerprints(items)),
        system: system_result.or_else(|| system.map(stable_json_fingerprint)),
        tools: tools_result.or_else(|| tools.map(stable_json_fingerprint)),
    })
}

fn prefix_matches(current: &[u64], previous: &[u64]) -> bool {
    if previous.len() > current.len() {
        return false;
    }
    current[..previous.len()] == *previous
}

fn common_prefix_len(current: &[u64], previous: &[u64]) -> usize {
    current
        .iter()
        .zip(previous.iter())
        .take_while(|(current, previous)| current == previous)
        .count()
}

/// Log a privacy-preserving fingerprint of the provider-specific prompt payload.
///
/// `payload` should be the prompt/cache-relevant request shape after provider-specific
/// normalization, not the high-level Jcode message list. Do not include volatile transport
/// IDs unless they are intentionally part of the cache key. `items` should be the ordered
/// provider-visible message/content array so prefix drift can be diagnosed by index.
#[allow(clippy::too_many_arguments)]
pub fn log_provider_canonical_input(
    provider: &str,
    model: &str,
    format: &str,
    payload: &Value,
    items: &[Value],
    system: Option<&Value>,
    tools: Option<&Value>,
    tool_count: Option<usize>,
    extra_fields: &[(&str, String)],
) {
    let fingerprints = canonical_fingerprints(payload, items, system, tools);
    log_canonical_fingerprints(
        provider,
        model,
        format,
        fingerprints,
        items.len(),
        tool_count,
        extra_fields,
    );
}

/// Log a borrowed canonical object without cloning its potentially large fields.
///
/// `fields` must contain unique keys in the same order as the canonical JSON
/// object (lexicographic order for serde_json's default map). Include explicit
/// null values for absent fields when the historical object included them.
/// No field references or serialized payload bytes survive this call.
#[allow(clippy::too_many_arguments)]
pub fn log_provider_canonical_input_fields(
    provider: &str,
    model: &str,
    format: &str,
    fields: &[(&str, &Value)],
    items: &[Value],
    system: Option<&Value>,
    tools: Option<&Value>,
    tool_count: Option<usize>,
    extra_fields: &[(&str, String)],
) -> WireInput {
    debug_assert!(fields.windows(2).all(|pair| pair[0].0 < pair[1].0));
    let fingerprints = object_fingerprints(fields.iter().copied(), items, system, tools)
        .unwrap_or_else(|| CanonicalFingerprints {
            // Value-to-Vec encoding is infallible in normal use. Match the
            // historical empty encoding fallback rather than retaining a prefix.
            request: (stable_hash_str(""), 0),
            items: item_fingerprints(items),
            system: system.map(stable_json_fingerprint),
            tools: tools.map(stable_json_fingerprint),
        });
    log_canonical_fingerprints(
        provider,
        model,
        format,
        fingerprints,
        items.len(),
        tool_count,
        extra_fields,
    )
}

#[allow(clippy::too_many_arguments)]
fn log_canonical_fingerprints(
    provider: &str,
    model: &str,
    format: &str,
    fingerprints: CanonicalFingerprints,
    item_count: usize,
    tool_count: Option<usize>,
    extra_fields: &[(&str, String)],
) -> WireInput {
    let (request_hash, request_json_chars) = fingerprints.request;
    let (item_hashes, input_hash) = fingerprints.items;
    let item_hashes_hash = stable_hash_json(&item_hashes);
    let (system_hash, system_json_chars) = fingerprints.system.unzip();
    let (tools_hash, tools_json_chars) = fingerprints.tools.unzip();
    let first_item_hash = item_hashes.first().copied();
    let last_item_hash = item_hashes.last().copied();

    let log_context = jcode_logging::current_context_snapshot();
    let session_key = log_context.session.as_deref().unwrap_or("no-session");
    let key = format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}",
        session_key, provider, model, format
    );
    let snapshot = ProviderInputSnapshot {
        request_hash,
        item_hashes: item_hashes.clone(),
        item_hashes_hash,
        system_hash,
        tools_hash,
        captured_at: Instant::now(),
    };

    let previous = PROVIDER_INPUT_BASELINES
        .lock()
        .map(|mut baselines| {
            let previous = baselines.insert(key, snapshot);
            prune_stale_baselines(&mut baselines);
            previous
        })
        .ok()
        .flatten();

    let previous_age_secs = previous
        .as_ref()
        .map(|previous| previous.captured_at.elapsed().as_secs());
    let request_changed = previous
        .as_ref()
        .map(|previous| previous.request_hash != request_hash);
    let item_hashes_changed = previous
        .as_ref()
        .map(|previous| previous.item_hashes_hash != item_hashes_hash);
    let prefix_matches = previous
        .as_ref()
        .map(|previous| prefix_matches(&item_hashes, &previous.item_hashes));
    let common_prefix_items = previous
        .as_ref()
        .map(|previous| common_prefix_len(&item_hashes, &previous.item_hashes));
    let first_changed_item_index = common_prefix_items
        .zip(previous.as_ref().map(|previous| previous.item_hashes.len()))
        .and_then(|(common, previous_len)| (common < previous_len).then_some(common));
    let previous_item_count = previous.as_ref().map(|previous| previous.item_hashes.len());
    let system_changed = previous
        .as_ref()
        .map(|previous| previous.system_hash != system_hash);
    let tools_changed = previous
        .as_ref()
        .map(|previous| previous.tools_hash != tools_hash);

    let mut extras = String::new();
    for (key, value) in extra_fields {
        if !key.is_empty() && !value.is_empty() {
            extras.push(' ');
            extras.push_str(key);
            extras.push('=');
            extras.push_str(value);
        }
    }

    jcode_logging::info(&format!(
        "PROVIDER_CANONICAL_INPUT: provider={} model={} format={} request_hash={} request_json_chars={} \
         input_hash={} item_count={} previous_item_count={:?} item_hashes_hash={} first_item_hash={:?} last_item_hash={:?} \
         previous_age_secs={:?} prefix_matches={:?} common_prefix_items={:?} first_changed_item_index={:?} \
         request_changed={:?} item_hashes_changed={:?} system_hash={:?} system_json_chars={:?} system_changed={:?} \
         tools_hash={:?} tools_json_chars={:?} tool_count={:?} tools_changed={:?}{}",
        provider,
        model,
        format,
        request_hash,
        request_json_chars,
        input_hash,
        item_count,
        previous_item_count,
        item_hashes_hash,
        first_item_hash,
        last_item_hash,
        previous_age_secs,
        prefix_matches,
        common_prefix_items,
        first_changed_item_index,
        request_changed,
        item_hashes_changed,
        system_hash,
        system_json_chars,
        system_changed,
        tools_hash,
        tools_json_chars,
        tool_count,
        tools_changed,
        extras,
    ));
    // Hand the hashes we already computed to the request's own consumer. The
    // logging baseline above can include failed requests or other sessions.
    WireInput {
        system: system_hash,
        tools: tools_hash,
        items: item_hashes,
    }
}

#[cfg(test)]
#[path = "fingerprint_borrowed_tests.rs"]
mod borrowed_tests;

#[cfg(test)]
#[path = "fingerprint_tests.rs"]
mod optimization_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stable_hash_preserves_sha256_prefix_and_big_endian_order() {
        assert_eq!(stable_hash_str(""), 0xe3b0_c442_98fc_1c14);
        assert_eq!(stable_hash_str("abc"), 0xba78_16bf_8f01_cfea);
        assert_eq!(stable_hash_json(&json!([])), 0x4f53_cda1_8c2b_aa0c);
    }

    #[test]
    fn prefix_matching_allows_append_only_growth() {
        assert!(prefix_matches(&[1, 2, 3], &[1, 2]));
    }

    #[test]
    fn prefix_matching_detects_changed_prefix() {
        assert!(!prefix_matches(&[1, 9, 3], &[1, 2]));
        assert_eq!(common_prefix_len(&[1, 9, 3], &[1, 2]), 1);
    }

    #[test]
    fn stale_baselines_are_pruned_once_map_is_large() {
        let snapshot = |age: std::time::Duration| ProviderInputSnapshot {
            request_hash: 0,
            item_hashes: vec![1, 2, 3],
            item_hashes_hash: 0,
            system_hash: None,
            tools_hash: None,
            captured_at: Instant::now().checked_sub(age).unwrap_or_else(Instant::now),
        };
        let old = BASELINE_MAX_AGE + std::time::Duration::from_secs(1);
        let mut small: HashMap<String, ProviderInputSnapshot> =
            HashMap::from([("old".to_string(), snapshot(old))]);
        prune_stale_baselines(&mut small);
        assert_eq!(small.len(), 1, "small maps are not scanned");

        let mut large: HashMap<String, ProviderInputSnapshot> = (0..BASELINE_PRUNE_THRESHOLD)
            .map(|i| (format!("old{i}"), snapshot(old)))
            .collect();
        large.insert("fresh".into(), snapshot(std::time::Duration::ZERO));
        prune_stale_baselines(&mut large);
        assert_eq!(large.keys().collect::<Vec<_>>(), vec!["fresh"]);
    }

    #[test]
    fn json_hashes_are_content_sensitive() {
        assert_ne!(
            stable_hash_json(&json!({"a": 1})),
            stable_hash_json(&json!({"a": 2}))
        );
    }

    #[test]
    fn pool_index_pins_a_session_and_spreads_over_the_pool() {
        assert_eq!(
            pool_index(Some("session-a"), 5),
            pool_index(Some("session-a"), 5)
        );
        for len in 2..=5 {
            let used: std::collections::BTreeSet<usize> = (0..200)
                .map(|n| pool_index(Some(format!("session-{n}").as_str()), len))
                .collect();
            assert_eq!(used.len(), len, "every entry of a {len}-key pool is used");
        }
        assert_eq!(pool_index(None, 5), 0);
        assert_eq!(pool_index(Some(""), 5), 0);
        assert_eq!(pool_index(Some("session-a"), 0), 0);
    }
}
