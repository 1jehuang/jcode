const AUTO_RELOAD_LOOP_GUARD_ENV: &str = "JCODE_AUTO_RELOAD_LOOP_GUARD";
const AUTO_RELOAD_LOOP_WINDOW_SECS: u64 = 30;
const AUTO_RELOAD_LOOP_MAX_ATTEMPTS: u32 = 2;

fn parse_auto_reload_loop_guard(raw: &str) -> Option<(u64, u32)> {
    let (ts, count) = raw.split_once(':')?;
    match (ts.parse(), count.parse()) {
        (Ok(ts), Ok(count)) => Some((ts, count)),
        _ => None,
    }
}

pub(in crate::tui::app::remote) fn record_auto_reload_attempt() {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let prev = jcode_env::var_os(AUTO_RELOAD_LOOP_GUARD_ENV);
    let next = format_next_auto_reload_loop_guard(
        prev.as_deref().and_then(std::ffi::OsStr::to_str),
        now_secs,
    );
    crate::env::set_var(AUTO_RELOAD_LOOP_GUARD_ENV, next);
}

pub(super) fn auto_reload_loop_guard_tripped() -> bool {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let raw = jcode_env::var_os(AUTO_RELOAD_LOOP_GUARD_ENV);
    auto_reload_loop_guard_tripped_at(raw.as_deref().and_then(std::ffi::OsStr::to_str), now_secs)
}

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
