use super::*;

pub(super) fn format_next_auto_reload_loop_guard(prev: Option<&str>, now_secs: u64) -> String {
    let next_count = prev
        .and_then(parse_auto_reload_loop_guard)
        .filter(|(ts, _)| now_secs.saturating_sub(*ts) <= AUTO_RELOAD_LOOP_WINDOW_SECS)
        .map(|(_, count)| count.saturating_add(1))
        .unwrap_or(1);
    format!("{now_secs}:{next_count}")
}

pub(super) fn auto_reload_loop_guard_tripped_at(raw: Option<&str>, now_secs: u64) -> bool {
    raw.and_then(parse_auto_reload_loop_guard)
        .is_some_and(|(ts, count)| {
            now_secs.saturating_sub(ts) <= AUTO_RELOAD_LOOP_WINDOW_SECS
                && count >= AUTO_RELOAD_LOOP_MAX_ATTEMPTS
        })
}

pub(super) fn clear_auto_reload_loop_guard() {
    if jcode_env::var_os(AUTO_RELOAD_LOOP_GUARD_ENV).is_some() {
        crate::env::remove_var(AUTO_RELOAD_LOOP_GUARD_ENV);
    }
}
