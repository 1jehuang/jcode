use super::*;

// Keep pool selection and command provenance in a single registry snapshot.
pub(super) enum Target<'a> {
    Local,
    Offline,
    Pool(&'a str, SessionWorkerConfig),
}

pub(super) fn session_worker_config(session_id: &str) -> Target<'_> {
    let registered = SESSION_WORKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned();
    let route = policy::select(
        policy::scoped(session_id),
        worker_required(session_id),
        WORKER_MODE.load(Ordering::Relaxed),
        registered.as_ref().map(|cfg| cfg.command.is_empty()),
    );
    match route {
        policy::Route::Local => Target::Local,
        policy::Route::Offline => Target::Offline,
        policy::Route::Attached | policy::Route::DedicatedCommand => match registered {
            Some(cfg) => Target::Pool(session_id, cfg),
            None => Target::Offline,
        },
        policy::Route::Default => match worker_command() {
            Some(command) => Target::Pool(
                GLOBAL_POOL_KEY,
                SessionWorkerConfig {
                    command,
                    working_dir: jcode_env::var_os(WORKDIR_ENV).map(PathBuf::from),
                },
            ),
            None => Target::Local,
        },
    }
}
