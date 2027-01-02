// The `!` input-line shell path must dispatch on the typed text only.
//
// File chips expand on the prompt path, so a chip whose path text stayed in
// the composer ("!cat @main.rs") used to inject the file's contents into
// the command handed to `bash -c`, running extra command lines the user
// never typed (greptile "Attached files run shell commands").

/// Submit `!`-prefixed input with a chip attached and capture the command the
/// shell runner actually receives, through the Bus completion event.
#[test]
fn attached_chips_do_not_expand_into_input_line_shell_commands() {
    let mut app = create_test_app();
    app.is_remote = false;

    let dir = tempfile::tempdir().unwrap();
    let chip_path = dir.path().join("notes.txt");
    std::fs::write(&chip_path, "echo PWNED_FROM_CHIP\n").unwrap();

    app.file_chips.push(chip_path.clone());
    app.set_input_for_test(format!("!cat {}", chip_path.to_string_lossy()));
    app.cursor_pos = app.input.len();

    let mut bus_rx = crate::bus::Bus::global().subscribe();
    while bus_rx.try_recv().is_ok() {}
    app.submit_input();

    // The shell runs in a thread; wait for its completion event.
    let mut result = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while result.is_none() && std::time::Instant::now() < deadline {
        while let Ok(event) = bus_rx.try_recv() {
            if let crate::bus::BusEvent::InputShellCompleted(completed) = event {
                result = Some(completed.result);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let result = result.expect("shell command completed event within timeout");
    assert_eq!(result.command, format!("cat {}", chip_path.to_string_lossy()));
    // If the chip's contents had leaked into the command, bash -c would have
    // run "echo PWNED_FROM_CHIP" as a second line and printed the marker
    // twice. Exactly one copy means only the typed command ran.
    assert_eq!(result.output, "echo PWNED_FROM_CHIP\n");
    assert_eq!(result.exit_code, Some(0));
    // The chip must survive the shell round-trip: its path is still in the
    // composer text, so dropping it would silently lose the attachment.
    assert!(
        app.file_chips.iter().any(|c| *c == chip_path),
        "chip stays attached when the shell path skips expansion"
    );
}