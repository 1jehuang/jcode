//! Background task IDs identify records but do not authorize access.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn matches(session: &str, task: &str, owner: &str, stored_task: &str) -> bool {
    session == owner && task == stored_task
}
