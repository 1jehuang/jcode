//! Input filter parsing and validation for session search.

use super::*;

impl SearchInput {
    pub(super) fn prepare(
        self,
        current_session_id: String,
    ) -> Result<(String, QueryProfile, SearchOptions), String> {
        let limit = validate_bounded_usize(self.limit, DEFAULT_LIMIT, 1, MAX_LIMIT, "limit")?;
        let max_per_session = validate_bounded_usize(
            self.max_per_session,
            DEFAULT_MAX_PER_SESSION,
            1,
            MAX_MAX_PER_SESSION,
            "max_per_session",
        )?
        .min(limit);
        let context_before = validate_bounded_usize(
            self.context_before,
            0,
            0,
            MAX_CONTEXT_MESSAGES,
            "context_before",
        )?;
        let context_after = validate_bounded_usize(
            self.context_after,
            0,
            0,
            MAX_CONTEXT_MESSAGES,
            "context_after",
        )?;
        let exhaustive = self.exhaustive.unwrap_or(false);
        let max_scan_sessions = validate_bounded_usize(
            self.max_scan_sessions,
            DEFAULT_MAX_SCAN_SESSIONS,
            1,
            MAX_MAX_SCAN_SESSIONS,
            "max_scan_sessions",
        )?;
        let options = SearchOptions {
            current_session_id,
            working_dir_filter: self.working_dir,
            limit,
            max_per_session,
            include_current: self.include_current.unwrap_or(false),
            include_tools: self.include_tools.unwrap_or(false),
            include_system: self.include_system.unwrap_or(false),
            include_external: self.include_external.unwrap_or(true),
            role_filter: parse_role_filter(self.role.as_deref())?,
            provider_filter: normalize_optional_filter(self.provider),
            model_filter: normalize_optional_filter(self.model),
            source_filter: normalize_source_filter(self.source.as_deref())?,
            saved_filter: self.saved,
            debug_filter: self.debug,
            canary_filter: self.canary,
            after: parse_datetime_filter(self.after.as_deref(), "after")?,
            before: parse_datetime_filter(self.before.as_deref(), "before")?,
            context_before,
            context_after,
            max_scan_sessions: if exhaustive {
                usize::MAX
            } else {
                max_scan_sessions
            },
            exhaustive,
        };
        let query = QueryProfile::new(&self.query);
        if query.is_empty() {
            return Err("Query cannot be empty.".into());
        }
        if !query.is_actionable() {
            return Err(format!(
                "Query '{}' is too generic after removing common stop words. Add at least one distinctive keyword.",
                self.query.trim()
            ));
        }
        Ok((self.query, query, options))
    }
}

pub(super) fn validate_bounded_usize(
    value: Option<i64>,
    default: usize,
    min: usize,
    max: usize,
    name: &str,
) -> std::result::Result<usize, String> {
    let Some(value) = value else {
        return Ok(default);
    };
    if value < min as i64 || value > max as i64 {
        return Err(format!(
            "{name} must be between {min} and {max}; received {value}."
        ));
    }
    Ok(value as usize)
}

pub(super) fn parse_role_filter(
    raw: Option<&str>,
) -> std::result::Result<Option<RoleFilter>, String> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    if raw.eq_ignore_ascii_case("all") {
        return Ok(None);
    }
    RoleFilter::parse(raw).map(Some).ok_or_else(|| {
        format!("role must be one of all, user, assistant, or metadata; received {raw}.")
    })
}

pub(super) fn normalize_optional_filter(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

pub(super) fn normalize_source_filter(
    raw: Option<&str>,
) -> std::result::Result<Option<String>, String> {
    let Some(source) = raw.map(str::trim).filter(|source| !source.is_empty()) else {
        return Ok(None);
    };
    let normalized = source.to_ascii_lowercase();
    match normalized.as_str() {
        "all" => Ok(None),
        "jcode" | "claude" | "claude-code" | "codex" | "pi" | "opencode" | "cursor" => {
            Ok(Some(normalized.replace("claude-code", "claude")))
        }
        _ => Err(format!(
            "source must be one of all, jcode, claude, codex, pi, opencode, or cursor; received {source}."
        )),
    }
}

pub(super) fn parse_datetime_filter(
    raw: Option<&str>,
    name: &str,
) -> std::result::Result<Option<DateTime<Utc>>, String> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Ok(Some(dt.with_timezone(&Utc)));
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let Some(naive) = date.and_hms_opt(0, 0, 0) else {
            return Err(format!("{name} has an invalid date: {raw}."));
        };
        return Ok(Some(DateTime::from_naive_utc_and_offset(naive, Utc)));
    }
    Err(format!(
        "{name} must be an RFC3339 timestamp or YYYY-MM-DD date; received {raw}."
    ))
}
