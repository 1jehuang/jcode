//! Pure production eligibility policy shared by model ranking and its proof harness.
//!
//! A named GPT release profile is still a general flagship. Tier/modality
//! suffixes are not: a newer mini, Codex, or Pro route must not silently replace
//! the user's general model. Callers normalize provider/date/context wrappers.

/// Tier, modality and specialization labels are not release codenames. Use
/// the same exclusions for local selection, relay bootstrap and failover.
/// Gemini's required `pro` token is handled by its family-specific parser.
pub const NON_FLAGSHIP_TIER_WORDS: &[&str] = &[
    "mini",
    "nano",
    "spark",
    "haiku",
    "flash",
    "lite",
    "small",
    "tiny",
    "instant",
    "codex",
    "code",
    "coder",
    "coding",
    "codegen",
    "review",
    "pro",
    "chat",
    "web",
    "audio",
    "realtime",
    "image",
    "tts",
    "stt",
    "speech",
    "embed",
    "embedding",
    "embeddings",
    "rerank",
    "reranker",
    "instruct",
    "research",
    "healthcare",
    "fast",
    "video",
    "vision",
    "transcribe",
    "transcription",
    "diarize",
    "translate",
    "translation",
    "ocr",
    "search",
    "guard",
    "moderation",
    "safety",
    "reward",
    "deep",
    "thinking",
    "reasoning",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
];

pub fn parse_gpt_frontier_version(model: &str) -> Option<Vec<u64>> {
    let remainder = model.strip_prefix("gpt-")?;
    let mut parts = remainder.split('-');
    let release = parts.next()?;
    // Non-numeric or overflowing versions are not frontier candidates. A catalogue
    // may freely contain such model IDs: failing this predicate is not an error.
    if !release
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    let Ok(mut version) = release
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
    else {
        return None;
    };
    let mut named_profile = false;
    for part in parts {
        if part.is_empty() {
            return None;
        }
        if !named_profile && part.bytes().all(|byte| byte.is_ascii_digit()) {
            let Ok(number) = part.parse() else {
                return None;
            };
            version.push(number);
            continue;
        }
        // One alphabetic codename is allowed without a release-specific list.
        // Additional suffixes (including an attached specialization) are not.
        if named_profile || !part.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return None;
        }
        if NON_FLAGSHIP_TIER_WORDS.contains(&part) {
            return None;
        }
        named_profile = true;
    }
    Some(version)
}

/// Normalize a model id for flagship-preference comparison: lowercase, drop a
/// `[1m]` long-context suffix, strip a trailing 8-digit `-YYYYMMDD` date so live
/// dated ids (`claude-haiku-4-5-20251001`) match bare canonical ids
/// (`claude-haiku-4-5`), and strip hosted-vendor prefixes/suffixes so Bedrock and
/// proxy ids line up with the curated bare ids.
///
/// Examples:
///   `us.anthropic.claude-opus-4-20250514-v1:0` -> `claude-opus-4`
///   `anthropic.claude-3-5-sonnet-20241022-v2:0` -> `claude-3-5-sonnet`
///   `accounts/fireworks/models/qwen3-coder` -> `qwen3-coder`
///   `models/gemini-3-pro-preview` -> `gemini-3-pro`
pub fn normalize_model_for_preference(model: &str) -> String {
    let mut id = crate::model_id::canonical(model);
    // The combined picker qualifies native Grok subscription IDs, while
    // its own /models endpoint and single-provider runtime use bare IDs.
    if let Some(rest) = id.strip_prefix("grok-build:") {
        id = rest.to_owned();
    }

    // Drop a `/`-qualified path prefix (`accounts/x/models/y`, `models/gemini`).
    if let Some(idx) = id.rfind('/') {
        id = id[idx + 1..].to_string();
    }

    // Drop a trailing Bedrock version tag (`-v1:0`, `-v2:0`, `:0`).
    if let Some(idx) = id.find(":0") {
        id = id[..idx].to_string();
    }
    if let Some(stripped) = strip_trailing_bedrock_version(&id) {
        id = stripped;
    }

    // Drop compact dates (Claude) and ISO dates (OpenAI). A dated snapshot
    // is a spelling of the same release, not three extra version components.
    id = crate::model_id::strip_date_suffix(&id).to_string();
    if let Some((base, suffix)) = id
        .len()
        .checked_sub(11)
        .and_then(|i| id.split_at_checked(i))
        && suffix.bytes().enumerate().all(|(i, b)| match i {
            0 | 5 | 8 => b == b'-',
            _ => b.is_ascii_digit(),
        })
    {
        id.truncate(base.len());
    }

    // Drop a trailing `-preview`/`-exp`/`-latest` marketing suffix so Gemini
    // preview ids match their canonical family entry.
    for suffix in ["-preview", "-exp", "-latest"] {
        if let Some(base) = id.strip_suffix(suffix) {
            id = base.to_string();
        }
    }

    // Drop a leading hosted-vendor segment (`anthropic.`, `us.anthropic.`,
    // `meta.`, `amazon.`, `mistral.`) so `anthropic.claude-opus-4` matches the
    // curated `claude-opus-4`. Keep `amazon.nova`/`meta.llama`/`mistral.` whole
    // because those families are listed with their vendor prefix in
    // `ALL_BEDROCK_MODELS`; only strip the region + the redundant `anthropic.`.
    id = strip_bedrock_region_prefix(&id);
    if let Some(rest) = id.strip_prefix("anthropic.") {
        id = rest.to_string();
    }

    // Copilot and OpenRouter spell Claude releases with dots
    // (`claude-opus-4.6`) while the curated catalog uses hyphens
    // (`claude-opus-4-6`). Without this, dotted ids never match the curated
    // order and Copilot/Desktop fall back to arbitrary catalog order.
    if id.starts_with("claude-") {
        id = id.replace('.', "-");
    }

    id
}

/// Strip a leading Bedrock region routing segment (`us.`, `eu.`, `apac.`,
/// `us-gov.`) from a model id.
fn strip_bedrock_region_prefix(id: &str) -> String {
    for region in [
        "us-gov.", "us.", "eu.", "apac.", "ap.", "au.", "jp.", "global.",
    ] {
        if let Some(rest) = id.strip_prefix(region) {
            return rest.to_string();
        }
    }
    id.to_string()
}

/// Strip a trailing Bedrock version tag like `-v1`, `-v2` (after the `:0` has
/// already been removed). Returns `None` when there is no such tag.
fn strip_trailing_bedrock_version(id: &str) -> Option<String> {
    let (head, tail) = id.rsplit_once('-')?;
    let is_version_tag =
        tail.len() >= 2 && tail.starts_with('v') && tail[1..].chars().all(|c| c.is_ascii_digit());
    is_version_tag.then(|| head.to_string())
}
