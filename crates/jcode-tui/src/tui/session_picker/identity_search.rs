//! Names and locations describe the session itself, unlike transcript mentions.
#[cfg(test)]
use super::SessionInfo;
use super::transcript_search::lowercase_field;

/// Complete structured matches lead. An exact animal/name and actual cloud
/// ownership break ties, so `swan cloud` finds the cloud swan even if renamed.
/// Partial identity matches must not elevate unrelated transcript results.
#[cfg(test)]
pub(super) fn rank(session: &SessionInfo, tokens: &[String]) -> (bool, bool, bool) {
    rank_fields(
        [
            session.id.as_str(),
            session.short_name.as_str(),
            session.title.as_str(),
            session.save_label.as_deref().unwrap_or(""),
            session.working_dir.as_deref().unwrap_or(""),
            session.server_name.as_deref().unwrap_or(""),
        ],
        session.server_icon.as_deref() == Some("☁"),
        tokens,
    )
}

pub(super) fn rank_fields(fields: [&str; 6], cloud: bool, tokens: &[String]) -> (bool, bool, bool) {
    if tokens.is_empty() {
        return (false, false, false);
    }
    // A generated conversation title is topical evidence, not a structured
    // identity. Including it here made any title substring outrank even strong
    // user-prompt evidence before SearchRank was ever compared. Title matches
    // remain searchable and ranked by the normal metadata scorer.
    let [id, name, _title, label, directory, server] = fields.map(lowercase_field);
    let fields = [&id, &name, &label, &directory, &server];
    let complete = tokens.iter().all(|token| {
        (cloud && token == "cloud") || fields.iter().any(|field| field.contains(token.as_str()))
    });
    if !complete {
        return (false, false, false);
    }
    // Keep substring hits searchable, but only an explicit identifier
    // should jump ahead of real prompts. A project path often contains
    // common query terms unrelated to the request.
    let exact_name = tokens
        .iter()
        .any(|token| token == name.as_ref() || token == id.as_ref() || token == server.as_ref())
        || (!label.is_empty()
            && label
                .split_whitespace()
                .eq(tokens.iter().map(String::as_str)))
        || tokens
            .iter()
            .all(|token| token.contains('/') && directory.contains(token.as_str()));
    let cloud_location = cloud && tokens.iter().any(|token| token == "cloud");
    (true, exact_name, cloud_location)
}
