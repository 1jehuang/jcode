//! Purpose: suggest workflow and display-setting arguments without applying changes.
//! Invariants: Branch order and one-line descriptions retain legacy completion behavior.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_settings.rs
//! ├── crates/jcode-tui/src/tui/app.rs
//! └── crates/jcode-tui/src/tui/app/completion_candidates.rs
//! Inbound consuming file tree:
//! crates/jcode-tui/src/tui/app/completion_arguments_settings.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs
use crate::tui::app::App;
impl App {
    pub(super) fn workflow_setting_suggestions(
        &self,
        input: &str,
        prefix: &str,
    ) -> Option<Vec<(String, &'static str)>> {
        let candidates: Vec<(String, &'static str)> = if prefix.starts_with("/memory ") {
            vec![
                ("/memory on".into(), "Enable memory for this session"),
                ("/memory off".into(), "Disable memory for this session"),
                ("/memory status".into(), "Show memory feature status"),
            ]
        } else if prefix.starts_with("/improve ") {
            vec![
                (
                    "/improve plan".into(),
                    "Generate a ranked improve todo list without editing",
                ),
                (
                    "/improve resume".into(),
                    "Resume the last saved improve mode for this session",
                ),
                (
                    "/improve status".into(),
                    "Show current improve batch and inferred status",
                ),
                (
                    "/improve stop".into(),
                    "Stop improvement mode after the next safe point",
                ),
            ]
        } else if prefix.starts_with("/refactor ") {
            vec![
                (
                    "/refactor plan".into(),
                    "Generate a ranked refactor todo list without editing",
                ),
                (
                    "/refactor resume".into(),
                    "Resume the last saved refactor mode for this session",
                ),
                (
                    "/refactor status".into(),
                    "Show current refactor batch and inferred status",
                ),
                (
                    "/refactor stop".into(),
                    "Stop refactor mode after the next safe point",
                ),
            ]
        } else if prefix.starts_with("/swarm ") {
            vec![
                ("/swarm on".into(), "Enable swarm for this session"),
                ("/swarm off".into(), "Disable swarm for this session"),
                ("/swarm status".into(), "Show swarm feature status"),
            ]
        } else if prefix.starts_with("/overnight ") {
            vec![
                (
                    "/overnight 7".into(),
                    "Start a 7-hour supervised overnight run",
                ),
                (
                    "/overnight status".into(),
                    "Show latest overnight run status",
                ),
                ("/overnight log".into(), "Show recent overnight events"),
                ("/overnight review".into(), "Open the generated review page"),
                ("/overnight cancel".into(), "Request overnight cancellation"),
            ]
        } else if prefix.starts_with("/subscription ") {
            vec![("/subscription status".into(), "Show subscription status")]
        } else if prefix.starts_with("/alignment ") {
            vec![
                (
                    "/alignment status".into(),
                    "Show current and saved alignment",
                ),
                (
                    "/alignment centered".into(),
                    "Save centered alignment and apply it now",
                ),
                (
                    "/alignment left".into(),
                    "Save left-aligned layout and apply it now",
                ),
            ]
        } else if prefix.starts_with("/compact-notifications ") {
            vec![
                (
                    "/compact-notifications status".into(),
                    "Show whether notifications are compact",
                ),
                (
                    "/compact-notifications on".into(),
                    "Collapse swarm/file-activity notifications to one line",
                ),
                (
                    "/compact-notifications off".into(),
                    "Show full multi-line notification cards",
                ),
            ]
        } else if prefix.starts_with("/tool-call-details ") {
            vec![
                (
                    "/tool-call-details status".into(),
                    "Show whether technical details render on intent rows",
                ),
                (
                    "/tool-call-details on".into(),
                    "Show the dimmed technical detail next to tool intents",
                ),
                (
                    "/tool-call-details off".into(),
                    "Show only the intent on tool rows that have one",
                ),
            ]
        } else if prefix.starts_with("/show-agentgrep-output ") {
            vec![
                (
                    "/show-agentgrep-output status".into(),
                    "Show whether agentgrep output is shown inline",
                ),
                (
                    "/show-agentgrep-output on".into(),
                    "Render full agentgrep search results inline in chat",
                ),
                (
                    "/show-agentgrep-output off".into(),
                    "Show only the one-line agentgrep summary",
                ),
            ]
        } else if prefix.starts_with("/config ") {
            vec![
                ("/config init".into(), "Create a default config file"),
                ("/config create".into(), "Alias for /config init"),
                ("/config edit".into(), "Open the config file in $EDITOR"),
            ]
        } else {
            return None;
        };
        Some(self.rank_suggestions(input, candidates))
    }
}
