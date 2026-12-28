//! `/fold` command: toggle tool-output folding and persist it to config.

use super::super::{App, DisplayMessage};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FoldCommand {
    On,
    Off,
    Status,
}

pub(crate) fn parse_fold_command(trimmed: &str) -> Option<Result<FoldCommand, String>> {
    match trimmed {
        "/fold" => Some(Ok(FoldCommand::Status)),
        "/fold on" => Some(Ok(FoldCommand::On)),
        "/fold off" => Some(Ok(FoldCommand::Off)),
        "/fold status" => Some(Ok(FoldCommand::Status)),
        _ if trimmed.starts_with("/fold ") => Some(Err("Usage: /fold [on|off|status]".to_string())),
        _ => None,
    }
}

fn fold_status_message() -> String {
    let enabled = crate::config::config().features.output_folding;
    format!(
        "Output folding: {}. Folds large tool output once at capture time; \
         already-sent history is never rewritten, so provider prompt caches stay \
         valid. Folded results cite a ref id, which the model expands with the \
         fold_expand tool. Takes effect for new tool results immediately.",
        if enabled { "ON" } else { "OFF" }
    )
}

/// Single entry point for the `/fold` command chain. Returns true when handled.
pub(super) fn handle_fold_input(app: &mut App, input: &str) -> bool {
    let Some(command) = parse_fold_command(input) else {
        return false;
    };
    match command {
        Err(error) => app.push_display_message(DisplayMessage::error(error)),
        Ok(command) => handle_fold_command(app, command),
    }
    true
}

pub(super) fn handle_fold_command(app: &mut App, command: FoldCommand) {
    match command {
        FoldCommand::Status => {
            app.push_display_message(DisplayMessage::system(fold_status_message()));
        }
        FoldCommand::On | FoldCommand::Off => {
            let enable = matches!(command, FoldCommand::On);
            match crate::config::Config::set_output_folding(enable) {
                Ok(()) => {
                    app.set_status_notice(if enable { "fold: ON" } else { "fold: OFF" });
                    app.push_display_message(DisplayMessage::system(if enable {
                        "Output folding enabled. New large tool results are folded before \
                         they enter history. Persisted to config; already-sent messages \
                         are never rewritten."
                            .to_string()
                    } else {
                        "Output folding disabled. New tool results are stored as-is. \
                         Persisted to config."
                            .to_string()
                    }));
                }
                Err(err) => app.push_display_message(DisplayMessage::error(format!(
                    "Failed to persist output_folding to config: {}",
                    err
                ))),
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{FoldCommand, parse_fold_command};

    #[test]
    fn parse_matrix() {
        let cmd = |input: &str| parse_fold_command(input).expect("recognized fold input");
        assert_eq!(cmd("/fold"), Ok(FoldCommand::Status));
        assert_eq!(cmd("/fold on"), Ok(FoldCommand::On));
        assert_eq!(cmd("/fold off"), Ok(FoldCommand::Off));
        assert_eq!(cmd("/fold status"), Ok(FoldCommand::Status));
        assert!(parse_fold_command("/fold enable").unwrap().is_err());
        assert!(parse_fold_command("/folding").is_none());
        assert!(parse_fold_command("hello").is_none());
    }

    #[test]
    fn handler_round_trip_toggles_and_reports_status() {
        // Config persistence goes through the shared env overlay; hold the
        // test-env lock so parallel config-writers cannot adopt each other's
        // JCODE_HOME.
        let _env = crate::storage::lock_test_env();
        // Persisted config must not leak: point JCODE_HOME at a fresh temp
        // dir and restore both vars afterwards, even if a parent exported
        // JCODE_HOME or JCODE_OUTPUT_FOLDING into this test process.
        let prev_home = jcode_env::var_os("JCODE_HOME");
        let prev_folding = jcode_env::var_os("JCODE_OUTPUT_FOLDING");
        let home = tempfile::tempdir().unwrap();
        jcode_env::set_var("JCODE_HOME", home.path());
        // The env override beats the saved config, so a parent-exported
        // JCODE_OUTPUT_FOLDING must be masked while both toggle states are
        // asserted; the restore below puts it back.
        jcode_env::remove_var("JCODE_OUTPUT_FOLDING");
        crate::config::invalidate_config_cache();
        let mut app = crate::tui::app::tests::create_test_app();
        assert!(super::handle_fold_input(&mut app, "/fold on"));
        assert!(crate::config::config().features.output_folding);
        assert!(super::handle_fold_input(&mut app, "/fold off"));
        assert!(!crate::config::config().features.output_folding);
        assert!(super::handle_fold_input(&mut app, "/fold status"));
        assert!(super::handle_fold_input(&mut app, "/fold bogus"));
        assert!(!super::handle_fold_input(&mut app, "/not-fold"));
        assert!(!super::handle_fold_input(&mut app, "plain text"));
        match prev_home {
            Some(v) => jcode_env::set_var("JCODE_HOME", v),
            None => jcode_env::remove_var("JCODE_HOME"),
        }
        match prev_folding {
            Some(v) => jcode_env::set_var("JCODE_OUTPUT_FOLDING", v),
            None => jcode_env::remove_var("JCODE_OUTPUT_FOLDING"),
        }
        crate::config::invalidate_config_cache();
    }

    #[test]
    fn persist_failure_reports_error_not_panic() {
        // A config.toml that is actually a directory makes write() inside
        // save() fail; the handler must surface the error instead of
        // panicking. The directory must exist before the toggle runs, or
        // save() would happily create a regular file and the test would
        // pass without ever exercising the failure path.
        let _env = crate::storage::lock_test_env();
        let prev_home = jcode_env::var_os("JCODE_HOME");
        let prev_folding = jcode_env::var_os("JCODE_OUTPUT_FOLDING");
        let home = tempfile::tempdir().unwrap();
        jcode_env::set_var("JCODE_HOME", home.path());
        crate::config::invalidate_config_cache();
        std::fs::create_dir_all(home.path().join("config.toml")).unwrap();
        let mut app = crate::tui::app::tests::create_test_app();
        let handled = super::handle_fold_input(&mut app, "/fold on");
        assert!(handled);
        let _ = std::fs::remove_dir_all(home.path().join("config.toml"));
        match prev_home {
            Some(v) => jcode_env::set_var("JCODE_HOME", v),
            None => jcode_env::remove_var("JCODE_HOME"),
        }
        match prev_folding {
            Some(v) => jcode_env::set_var("JCODE_OUTPUT_FOLDING", v),
            None => jcode_env::remove_var("JCODE_OUTPUT_FOLDING"),
        }
        crate::config::invalidate_config_cache();
    }
}
