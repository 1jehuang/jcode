use super::*;

pub fn openai_compatible_profile_model_supports_chat(profile_id: &str, model: &str) -> bool {
    let config = crate::config::config();
    let profile = config.providers.get(profile_id).or_else(|| {
        config
            .providers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(profile_id))
            .map(|(_, profile)| profile)
    });
    profile
        .and_then(|profile| {
            profile
                .models
                .iter()
                .find(|entry| entry.id.trim().eq_ignore_ascii_case(model.trim()))
        })
        .is_none_or(crate::provider::named_provider_model_supports_chat)
}

/// A local Ollama login is not consent to use its remote `:cloud` or
/// `:<size>-cloud` routes. They remain selectable explicitly in the picker.
pub(crate) fn local_model_requires_selection(profile_id: &str, model: &str) -> bool {
    let ollama = profile_id.trim().eq_ignore_ascii_case(OLLAMA_PROFILE.id);
    if !ollama && !profile_id.trim().eq_ignore_ascii_case(LMSTUDIO_PROFILE.id) {
        return false;
    }
    model.chars().any(char::is_control)
        || (ollama
            && model
                .trim()
                .rsplit_once([':', '-'])
                .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("cloud")))
}

pub(super) fn newest_released_model_for_resolved_openai_compatible_profile(
    profile_id: &str,
    resolved: &ResolvedOpenAiCompatibleProfile,
    candidates: Option<&[&str]>,
) -> Option<String> {
    let mut cache = jcode_provider_openrouter::load_disk_cache_entry_for_namespace(&resolved.id)?;
    if cache
        .source_api_base
        .as_deref()
        .and_then(normalize_api_base)
        != normalize_api_base(&resolved.api_base)
    {
        return None;
    }
    if let Some(candidates) = candidates {
        let eligible: HashSet<_> = candidates.iter().copied().collect();
        cache
            .models
            .retain(|model| eligible.contains(model.id.trim()));
    }
    // Ranking is a pure function of the profile, its API base, and the cached
    // catalog, but costs ~8ms for OpenRouter's catalog. Every provider fork
    // (each client reconnect) resolves it, so remember the answer for this
    // exact catalog content. The key hashes the ranked inputs (ids and release
    // times), so two different catalogs never share an entry even if written
    // within the same second; the hash is ~100x cheaper than the ranking.
    type Key = (String, String, Option<String>, u64);
    static MEMO: std::sync::LazyLock<std::sync::Mutex<HashMap<Key, Option<String>>>> =
        std::sync::LazyLock::new(Default::default);
    let content_hash = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for model in &cache.models {
            model.id.hash(&mut hasher);
            model.created.hash(&mut hasher);
        }
        hasher.finish()
    };
    let key: Key = (
        profile_id.to_string(),
        resolved.api_base.clone(),
        cache.source_api_base.clone(),
        content_hash,
    );
    if let Some(hit) = MEMO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
    {
        return hit.clone();
    }
    let ranked = preferred_profile_catalog_model(profile_id, &cache.models);
    let mut memo = MEMO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if memo.len() > 64 {
        memo.clear();
    }
    memo.insert(key, ranked.clone());
    ranked
}

/// Rank the models returned by this exact built-in profile. Both fresh HTTP
/// responses and source-checked disk snapshots use this policy.
pub fn preferred_profile_catalog_model(
    profile_id: &str,
    models: &[jcode_provider_openrouter::ModelInfo],
) -> Option<String> {
    if !profile_uses_catalog_default(profile_id) {
        return None;
    }

    // Proxies with a curated flagship order (OpenRouter carries Claude/GPT
    // under vendor prefixes) rank by quality first. Plain recency picks
    // whatever shipped last; live, that put OpenRouter on
    // `mistralai/mistral-large-4-0` over `anthropic/claude-opus-5.5`.
    let chat: Vec<_> = models
        .iter()
        .filter(|model| !local_model_requires_selection(profile_id, &model.id))
        .map(|model| (model.id.trim(), model.created))
        .filter(|(id, _)| !id.is_empty() && crate::provider::is_listable_model_name(id))
        .collect();
    // Local servers can omit every release date and have no bundled model
    // to anchor a version comparison. Never guess among multiple undated IDs.
    if matches!(profile_id, "ollama" | "lmstudio")
        && let [(id, None)] = chat.as_slice()
    {
        return Some((*id).to_owned());
    }
    let chat_ids: Vec<_> = chat.iter().map(|&(id, _)| id).collect();
    if let Some(flagship) =
        crate::auth::lifecycle::ranked_flagship_for_provider(profile_id, &chat_ids)
    {
        return Some(flagship);
    }

    let dated = chat
        .iter()
        .enumerate()
        .filter_map(|(index, &(id, created))| {
            let tier = openai_compatible_model_quality_tier(id);
            Some((tier, created?, std::cmp::Reverse(index), id))
        })
        // Pick the strongest tier first, then the newest within that tier, then
        // catalog order. Ranking by quality *before* recency stops a brand-new
        // cheap/small model (e.g. a freshly released `*-flash`/`*-mini`) from
        // becoming the default of a heterogeneous proxy catalog (OpenCode Zen,
        // Groq, ...) when a stronger sibling is available.
        .max_by_key(|(tier, created, reverse_index, _)| (*tier, *created, *reverse_index))
        .map(|(_, created, _, id)| (id, created));
    // Many compatible /models responses do not contain a release timestamp.
    // Follow an unambiguous numbered sibling, not catalog order or a number
    // from a different family (often a parameter count or context size).
    let anchor = dated
        .map(|(id, _)| id)
        .or_else(|| openai_compatible_profile_by_id(profile_id)?.default_model)?;
    // A bigger number must not override a known, earlier release date. Some
    // vendors stamp a whole batch alike, so allow numeric ties within a batch.
    let siblings = chat
        .into_iter()
        .filter(|&(_, date)| date.is_none() || date == dated.map(|(_, created)| created));
    newest_numbered_sibling(anchor, siblings)
        .or_else(|| dated.map(|(id, _)| id))
        .map(str::to_owned)
}

/// Only a terminal numeric release may change: glm-4.9 -> glm-4.10,
/// MiniMax-M2.7 -> MiniMax-M3. Keep the full prefix (including the vendor)
/// and return the endpoint's original wire spelling. Never strip a specialist
/// suffix to manufacture a match or treat a snapshot date as a version.
fn newest_numbered_sibling<'a>(
    anchor: &str,
    models: impl Iterator<Item = (&'a str, Option<u64>)>,
) -> Option<&'a str> {
    fn release(id: &str) -> Option<(&str, Vec<u32>)> {
        let prefix = id.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        if prefix.is_empty() || prefix.len() == id.len() {
            return None;
        }
        let mut version = Vec::new();
        for part in id[prefix.len()..].split('.') {
            if part.len() > 3 {
                return None;
            }
            // A malformed component disqualifies the entire release, not just that part.
            let Ok(number) = part.parse::<u32>() else {
                return None;
            };
            version.push(number);
        }
        while version.last() == Some(&0) {
            version.pop();
        }
        Some((prefix, version))
    }
    let (family, _) = release(anchor)?;
    models
        .enumerate()
        .filter_map(|(index, (id, created))| {
            let (prefix, version) = release(id)?;
            prefix.eq_ignore_ascii_case(family).then_some((
                version,
                created.is_some(),
                std::cmp::Reverse(index),
                id,
            ))
        })
        .max()
        .map(|(_, _, _, id)| id)
}

/// Cheap/small/fast tier markers. A model id whose tokens include one of these
/// is a cheaper or smaller variant that must not become a profile's default
/// while a stronger sibling exists. Matched on whole tokens (split on
/// non-alphanumeric) so brand names like `minimax` are not mistaken for
/// `mini`/`max`.
const OPENAI_COMPAT_CHEAP_TIER_MARKERS: &[&str] = &[
    "mini",
    "nano",
    "lite",
    "small",
    "tiny",
    "flash",
    "instant",
    "air",
    "micro",
    "lightning",
    "haiku",
    "scout",
    "edge",
    "lowcost",
];

/// Flagship/strong tier markers. A model id whose tokens include one of these
/// advertises itself as a provider's top-tier or specialized-strong model.
const OPENAI_COMPAT_FLAGSHIP_TIER_MARKERS: &[&str] = &[
    "opus", "max", "ultra", "pro", "plus", "large", "coder", "code", "reasoner", "405b", "480b",
    "235b", "671b", "256b",
];

/// Coarse cross-vendor quality tier for an openai-compatible catalog model id
/// (higher is stronger): `2` = flagship-marked, `0` = cheap/small-marked, `1`
/// otherwise (a bare frontier id like `gpt-5.5` or `minimax-m2.7`).
///
/// This relies on the near-universal naming convention that cheaper variants
/// carry a size/speed marker (`mini`, `flash`, `air`, ...) and flagship variants
/// carry a top-tier marker (`max`, `pro`, `opus`, `coder`, ...). It is a coarse
/// heuristic only used to break the "newest model" tie sensibly; the user can
/// always override the selected model.
pub(super) fn openai_compatible_model_quality_tier(model_id: &str) -> u8 {
    let lower = model_id.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let has = |markers: &[&str]| markers.iter().any(|marker| tokens.contains(marker));
    // Flagship markers win when both are present (e.g. `qwen3-coder-30b`): a
    // strong-specialization signal outweighs a size token.
    if has(OPENAI_COMPAT_FLAGSHIP_TIER_MARKERS) {
        return 2;
    }
    if has(OPENAI_COMPAT_CHEAP_TIER_MARKERS) {
        return 0;
    }
    1
}
