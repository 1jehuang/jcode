#[test]
fn connected_settings_command_changes_the_decision_chooser_instead_of_prompting() {
    // `/settings` is handled locally, but the connected TUI only routes a
    // slash command to the local handlers when it is in REGISTERED_COMMANDS.
    // Unregistered, `/settings decisions off` went to the agent as a prompt
    // and the setting never changed.
    let mut app = create_test_app();
    app.is_remote = true;
    app.runtime_mode = crate::tui::app::AppRuntimeMode::RemoteClient;

    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    remote.mark_history_loaded();

    let input = "/settings show";
    rt.block_on(crate::tui::app::remote::submit_remote_slash_input(
        &mut app,
        &mut remote,
        crate::tui::app::input::PreparedInput {
            raw_input: input.to_string(),
            expanded: input.to_string(),
            images: vec![],
        },
    ))
    .expect("/settings must be dispatched as a local command");

    assert!(
        app.display_messages().iter().any(|message| {
            message.role != "user" && message.content.contains("Decision Chooser")
        }),
        "/settings output never reached the transcript, so the command was sent as a prompt"
    );
    assert!(
        app.display_messages()
            .iter()
            .all(|message| message.role != "user" || message.content != input),
        "an unregistered /settings was sent to the agent as a prompt"
    );
    // The gate `submit_remote_slash_input` consults before routing to the
    // local handlers. This is the assertion that fails if `/settings` leaves
    // the registry again.
    assert!(
        crate::tui::app::commands_dispatch::contains_registered_slash_command(
            "/settings decisions off"
        ),
        "/settings must be in REGISTERED_COMMANDS or connected input sends it as a prompt"
    );
}
