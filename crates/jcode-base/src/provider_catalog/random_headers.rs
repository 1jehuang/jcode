use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

/// Merge global and profile random header candidates; the profile wins per
/// header name (case-insensitive). Blank names, empty values, and empty
/// candidate lists are dropped.
pub fn merged_provider_random_header_candidates(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
) -> BTreeMap<String, Vec<String>> {
    let mut merged = BTreeMap::new();
    for (name, values) in global.random_headers.iter().chain(
        profile
            .iter()
            .flat_map(|profile| profile.random_headers.iter()),
    ) {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let values: Vec<String> = values
            .iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
        if values.is_empty() {
            continue;
        }
        merged.retain(|existing: &String, _| !existing.eq_ignore_ascii_case(name));
        merged.insert(name.to_string(), values);
    }
    merged
}

/// Validate merged random header candidates as HTTP name/value pairs,
/// attributing errors to the given config source label.
pub fn resolved_provider_random_header_candidates(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
    source_label: &str,
) -> anyhow::Result<BTreeMap<String, Vec<String>>> {
    let merged = merged_provider_random_header_candidates(global, profile);
    for (name, values) in &merged {
        reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
            anyhow::anyhow!(
                "{source_label} has invalid random header overrides: invalid provider header name '{name}': {err}"
            )
        })?;
        for value in values {
            reqwest::header::HeaderValue::from_str(value).map_err(|err| {
                anyhow::anyhow!(
                    "{source_label} has invalid random header overrides: invalid value for provider header '{name}': {err}"
                )
            })?;
        }
    }
    Ok(merged)
}

/// In-memory per-request rotation state: counts requests and switches to a
/// different candidate (when more than one distinct value exists) every `every`
/// outgoing requests (0 = disabled, 1 = every request, N = hold for N requests).
#[derive(Debug, Default)]
pub struct RandomHeaderRotation {
    pub every: u64,
    pub requests: u64,
    pub current: BTreeMap<String, String>,
}

impl RandomHeaderRotation {
    pub fn new(every: u64) -> Self {
        Self {
            every,
            requests: 0,
            current: BTreeMap::new(),
        }
    }

    pub fn every(&self) -> u64 {
        self.every
    }

    fn begin_request(&mut self) {
        self.requests = self.requests.wrapping_add(1);
    }

    fn pick(&mut self, name: &str, candidates: &[String]) -> Option<String> {
        use rand::seq::{IndexedRandom, IteratorRandom};
        let window = self.every.max(1);
        let need_pick = !self.current.contains_key(name)
            || self.requests.saturating_sub(1).is_multiple_of(window);
        if need_pick {
            let mut rng = rand::rng();
            let drawn = match self.current.get(name) {
                Some(prev) if candidates.iter().any(|candidate| candidate != prev) => candidates
                    .iter()
                    .filter(|candidate| *candidate != prev)
                    .choose(&mut rng)
                    .cloned(),
                _ => candidates.choose(&mut rng).cloned(),
            };
            if let Some(value) = drawn {
                self.current.insert(name.to_string(), value);
            }
        }
        self.current.get(name).cloned()
    }

    pub fn reset(&mut self) {
        self.requests = 0;
        self.current.clear();
    }
}

/// Effective rotation window: the profile value when > 0, else the global one
/// (0 = random headers disabled).
pub fn effective_random_headers_rotation_requests(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
) -> u64 {
    profile
        .map(|profile| profile.random_headers_rotation_requests)
        .filter(|value| *value > 0)
        .unwrap_or(global.random_headers_rotation_requests)
}

static SHARED_ROTATIONS: LazyLock<Mutex<HashMap<String, Arc<Mutex<RandomHeaderRotation>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn shared_rotation_key(
    scope: &str,
    api_base: &str,
    candidates: &BTreeMap<String, Vec<String>>,
    every: u64,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(scope.trim().to_ascii_lowercase().as_bytes());
    hasher.update([0]);
    hasher.update(api_base.trim().trim_end_matches('/').as_bytes());
    hasher.update([0]);
    hasher.update(every.to_le_bytes());
    hasher.update([0]);
    for (name, values) in candidates {
        hasher.update(name.to_ascii_lowercase().as_bytes());
        hasher.update([0]);
        for value in values {
            hasher.update(value.as_bytes());
            hasher.update([0]);
        }
        hasher.update([1]);
    }
    format!("{:x}", hasher.finalize())
}

/// Shared rotation state per `(scope, api_base, candidates, every)` so main,
/// subagents, swarm workers, and refreshes targeting the same profile share one
/// request counter while distinct profiles stay isolated.
pub fn shared_random_header_rotation(
    scope: &str,
    api_base: &str,
    candidates: &BTreeMap<String, Vec<String>>,
    every: u64,
) -> Arc<Mutex<RandomHeaderRotation>> {
    if every == 0 || candidates.is_empty() {
        return Arc::new(Mutex::new(RandomHeaderRotation::new(every)));
    }
    let key = shared_rotation_key(scope, api_base, candidates, every);
    let mut registry = SHARED_ROTATIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(
        registry
            .entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(RandomHeaderRotation::new(every)))),
    )
}

pub fn reset_shared_random_header_rotations_for_tests() {
    SHARED_ROTATIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

/// Static overrides with the rotated random candidate per name inserted on
/// top, so random headers win over same-named static entries. Rotation of 0
/// disables random headers entirely (static overrides returned unchanged).
pub fn effective_provider_http_header_overrides(
    static_overrides: &reqwest::header::HeaderMap,
    random_candidates: &BTreeMap<String, Vec<String>>,
    rotation: &mut RandomHeaderRotation,
) -> reqwest::header::HeaderMap {
    if rotation.every == 0 {
        return static_overrides.clone();
    }
    let mut headers = static_overrides.clone();
    rotation.begin_request();
    for (name, values) in random_candidates {
        let (Ok(header_name), Some(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            rotation.pick(name, values),
        ) else {
            continue;
        };
        if let Ok(header_value) = reqwest::header::HeaderValue::from_str(&value) {
            headers.insert(header_name, header_value);
        }
    }
    headers
}
