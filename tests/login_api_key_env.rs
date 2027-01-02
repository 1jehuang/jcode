#[test]
fn blank_key_variable_does_not_consume_a_piped_model_name() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("jcode");
    let input = root.path().join("answers");
    std::fs::write(&input, "\nmodel-name\n").unwrap();
    let stdin = std::fs::File::open(input).unwrap();
    let mut cursor = stdin.try_clone().unwrap();
    let output = jcode_env::command(env!("CARGO_BIN_EXE_jcode"))
        .current_dir(root.path())
        .env_clear()
        .env("HOME", root.path())
        .env("JCODE_HOME", &home)
        .env("JCODE_RUNTIME_DIR", root.path().join("run"))
        .env("JCODE_NO_TELEMETRY", "1")
        .args(["--no-update", "login", "--provider", "openai-compatible"])
        .args(["--api-key-env", "", "--no-validate"])
        .stdin(stdin)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--api-key-env"));
    assert_eq!(std::io::Seek::stream_position(&mut cursor).unwrap(), 0);
    assert!(!home.join("config/jcode/openai-compatible.env").exists());
}
