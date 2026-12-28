//! Decision shared by worker discovery and dispatch. No ambient lookups here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Attached,
    Offline,
    DedicatedCommand,
    Default,
    Local,
}

/// The gateway reserves `tenant::session`. Its client worker receives only
/// the unscoped session ID and invokes `execute_local` explicitly.
pub(crate) fn scoped(session: &str) -> bool {
    session.as_bytes().windows(2).any(|pair| pair == b"::")
}

pub(super) fn select(
    scoped: bool,
    required: bool,
    worker_mode: bool,
    registered_command_empty: Option<bool>,
) -> Route {
    if scoped || required {
        return match registered_command_empty {
            Some(true) => Route::Attached,
            _ => Route::Offline,
        };
    }
    if worker_mode {
        return Route::Local;
    }
    match registered_command_empty {
        Some(true) => Route::Attached,
        Some(false) => Route::DedicatedCommand,
        None => Route::Default,
    }
}
