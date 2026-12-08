//! Pure production eligibility policy shared by model ranking and its proof harness.
//!
//! A named GPT release profile is still a general flagship. Tier/modality
//! suffixes are not: a newer mini, Codex, or Pro route must not silently replace
//! the user's general model. Callers normalize provider/date/context wrappers.

pub(super) fn parse_gpt_frontier_version(model: &str) -> Option<Vec<u64>> {
    let remainder = model.strip_prefix("gpt-")?;
    let mut parts = remainder.split('-');
    let release = parts.next()?;
    // Non-numeric or overflowing versions are not frontier candidates. A catalogue
    // may freely contain such model IDs: failing this predicate is not an error.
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
        if [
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
            "pro",
            "chat",
            "audio",
            "realtime",
            "image",
            "tts",
            "embed",
            "embedding",
            "instruct",
            "research",
            "video",
            "vision",
            "transcribe",
            "transcription",
            "diarize",
            "search",
            "guard",
            "deep",
            "thinking",
        ]
        .contains(&part)
        {
            return None;
        }
        named_profile = true;
    }
    Some(version)
}
