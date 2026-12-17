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
}
