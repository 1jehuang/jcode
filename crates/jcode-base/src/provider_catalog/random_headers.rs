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

fn normalized_random_header_candidates(
    candidates: &BTreeMap<String, Vec<String>>,
) -> BTreeMap<String, Vec<String>> {
    let mut normalized = BTreeMap::new();
    for (name, values) in candidates {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let values = values
            .iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if !values.is_empty() {
            normalized.retain(|existing: &String, _| !existing.eq_ignore_ascii_case(name));
            normalized.insert(name.to_string(), values);
        }
    }
    normalized
}

fn random_header_file_candidates(
    files: &BTreeMap<String, String>,
    source_label: &str,
) -> anyhow::Result<BTreeMap<String, Vec<String>>> {
    let mut candidates = BTreeMap::new();
    for (name, configured_path) in files {
        let name = name.trim();
        let configured_path = configured_path.trim();
        if name.is_empty() || configured_path.is_empty() {
            continue;
        }

        let configured_path = std::path::Path::new(configured_path);
        let path = if configured_path.is_absolute() {
            configured_path.to_path_buf()
        } else {
            crate::config::Config::path()
                .and_then(|config| config.parent().map(|parent| parent.join(configured_path)))
                .unwrap_or_else(|| configured_path.to_path_buf())
        };
        let contents = std::fs::read_to_string(&path).map_err(|error| {
            anyhow::anyhow!(
                "{source_label} random header file for '{name}' could not be read from '{}': {error}",
                path.display()
            )
        })?;
        let values = contents
            .lines()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        if !values.is_empty() {
            candidates.retain(|existing: &String, _| !existing.eq_ignore_ascii_case(name));
            candidates.insert(name.to_string(), values);
        }
    }
    Ok(candidates)
}

fn merge_random_header_layer(
    merged: &mut BTreeMap<String, Vec<String>>,
    inline: &BTreeMap<String, Vec<String>>,
    files: &BTreeMap<String, String>,
    source_label: &str,
) -> anyhow::Result<()> {
    let inline = normalized_random_header_candidates(inline);
    let files = random_header_file_candidates(files, source_label)?;
    for name in inline.keys() {
        if files
            .keys()
            .any(|file_name| file_name.eq_ignore_ascii_case(name))
        {
            anyhow::bail!(
                "{source_label} configures random header '{name}' from both random_headers and random_header_files"
            );
        }
    }
    for (name, values) in inline.into_iter().chain(files) {
        merged.retain(|existing: &String, _| !existing.eq_ignore_ascii_case(&name));
        merged.insert(name, values);
    }
    Ok(())
}

/// Validate merged random header candidates as HTTP name/value pairs,
/// attributing errors to the given config source label.
pub fn resolved_provider_random_header_candidates(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
    source_label: &str,
) -> anyhow::Result<BTreeMap<String, Vec<String>>> {
    let mut merged = BTreeMap::new();
    merge_random_header_layer(
        &mut merged,
        &global.random_headers,
        &global.random_header_files,
        "[provider]",
    )?;
    if let Some(profile) = profile {
        merge_random_header_layer(
            &mut merged,
            &profile.random_headers,
            &profile.random_header_files,
            source_label,
        )?;
    }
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

/// Effective rotation window: a set profile value (including 0) wins; otherwise
/// the global value applies (0 = random headers disabled).
pub fn effective_random_headers_rotation_requests(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
) -> u64 {
    profile
        .and_then(|profile| profile.random_headers_rotation_requests)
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

/// Fingerprint of the effective header overrides so a saved catalog is scoped
/// to the exact header set that produced it. The same endpoint can serve
/// different models per `Authorization` or routing header, so every reader of
/// a disk cache must hash the same pair the fetcher hashed.
///
/// Redacting anything here would weaken the cache identity: the fingerprint is
/// a SHA-256 digest, never logged, and never persisted itself.
pub fn http_header_overrides_fingerprint(
    overrides: &reqwest::header::HeaderMap,
    random_candidates: &BTreeMap<String, Vec<String>>,
    rotation_every: u64,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut names: Vec<&str> = overrides.keys().map(|name| name.as_str()).collect();
    names.extend(random_candidates.keys().map(String::as_str));
    names.sort_unstable();
    names.dedup();
    for name in names {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        for value in overrides.get_all(name) {
            hasher.update(value.as_bytes());
            hasher.update([0]);
        }
    }
    // Hash the full candidate list, not a per-request pick, so the disk cache
    // identity stays stable across draws. The rotation SETTING (the window) is
    // config and belongs in the identity: toggling rotation on or off changes
    // which headers fetched the catalog. The draw counter and held picks are
    // per-request state and must stay out.
    hasher.update(b"rotation");
    hasher.update([0]);
    hasher.update(rotation_every.to_string().as_bytes());
    hasher.update([0]);
    for (name, values) in random_candidates {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        for value in values {
            hasher.update(value.as_bytes());
            hasher.update([0]);
        }
    }
    format!("{:x}", hasher.finalize())
}

/// The header fingerprint a catalog saved for `profile` today would carry,
/// resolved from config the same way the runtime resolves its transport
/// headers. Shared catalog readers compare the saved fingerprint against this
/// so a changed header set cannot reuse the previous account's model list.
///
/// Unparseable config falls back exactly as the refresh path does: empty
/// overrides, and a failed candidate resolution also disables rotation
/// (`every = 0`). Keeping the configured window while dropping the candidates
/// would fingerprint a catalog the fetcher never writes, so a successful
/// refresh would stay hidden from every reader.
pub fn catalog_headers_fingerprint(
    global: &crate::config::ProviderConfig,
    profile: Option<&crate::config::NamedProviderConfig>,
    source_label: &str,
) -> String {
    // Invalid header config cannot produce a fingerprint; log it and hash the
    // empty set the refresh path also falls back to, so readers stay in
    // lockstep with the fetcher instead of inventing a mismatch.
    let overrides = match crate::provider_catalog::resolved_provider_http_header_overrides(
        global,
        profile,
        source_label,
    ) {
        Ok(overrides) => overrides,
        Err(err) => {
            crate::logging::warn(&format!(
                "Ignoring invalid provider header overrides from {source_label} when fingerprinting the model catalog: {err}"
            ));
            Default::default()
        }
    };
    match resolved_provider_random_header_candidates(global, profile, source_label) {
        Ok(candidates) => {
            let every = effective_random_headers_rotation_requests(global, profile);
            http_header_overrides_fingerprint(&overrides, &candidates, every)
        }
        Err(err) => {
            crate::logging::warn(&format!(
                "Ignoring invalid provider random header overrides from {source_label} when fingerprinting the model catalog: {err}"
            ));
            http_header_overrides_fingerprint(&overrides, &BTreeMap::new(), 0)
        }
    }
}

/// True when a saved catalog may be reused: no fingerprint was recorded (a
/// cache written before the field existed), or it matches the configured
/// header set.
pub fn saved_catalog_headers_match(stored: Option<&str>, expected: &str) -> bool {
    stored.is_none_or(|stored| stored == expected)
}
