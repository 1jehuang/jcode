/// Provider call IDs are unique only within a session. Keep the two fields
/// distinct even if the provider uses our session namespace delimiter.
pub(super) fn key(session: &str, call: &str) -> (String, String) {
    (session.to_owned(), call.to_owned())
}
