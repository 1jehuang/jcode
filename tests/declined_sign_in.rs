#![cfg(unix)]
//! `--provider` startup after the user declines another tool's sign-in, answered on a real terminal.
use std::io::{Read, Write};

/// Answer "no" when `jcode --provider <provider> model list` offers the pi sign-in for `auth_key`.
fn decline(provider: &str, auth_key: &str, env: &[(&str, &str)]) -> (Option<i32>, String) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let auth = home.join("external/.pi/agent/auth.json");
    std::fs::create_dir_all(auth.parent().unwrap()).unwrap();
    let tokens = serde_json::json!({
        "type": "oauth",
        "access": "test-access",
        "refresh": "test-refresh",
        "expires": 4_102_444_800_000_i64
    });
    std::fs::write(&auth, serde_json::json!({ auth_key: tokens }).to_string()).unwrap();

    let (master, slave) = jcode_sys::openpty(40, 120).unwrap();
    let mut master = std::fs::File::from(master);
    let slave = std::fs::File::from(slave);
    let mut child = jcode_env::command(env!("CARGO_BIN_EXE_jcode"))
        .current_dir(root.path())
        .env_clear()
        .env("HOME", root.path())
        .env("JCODE_HOME", &home)
        .env("JCODE_NO_TELEMETRY", "1")
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm")
        // Nothing listens there, so no request leaves the machine.
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .envs(env.iter().copied())
        .args(["--no-update", "--provider", provider, "model", "list"])
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    master.write_all(b"n\n").unwrap();

    let mut output = Vec::new();
    let mut chunk = [0u8; 4096];
    // Linux reports the closed terminal as an error, macOS as end of file.
    while let Ok(read @ 1..) = master.read(&mut chunk) {
        output.extend_from_slice(&chunk[..read]);
    }
    let code = child.wait().unwrap().code();
    (code, String::from_utf8_lossy(&output).into_owned())
}

#[test]
fn declining_the_only_sign_in_stops_an_explicit_provider() {
    for (provider, auth_key) in [
        ("openai", "openai-codex"),
        ("claude", "anthropic"),
        ("gemini", "google-gemini-cli"),
    ] {
        let (code, output) = decline(provider, auth_key, &[]);
        assert!(output.contains("Trust this auth source"), "{output}");
        assert_eq!(code, Some(1), "{provider}: {output}");
        assert!(
            output.contains(&format!("Run `jcode login --provider {provider}`")),
            "{provider}: {output}"
        );
    }
}

#[test]
fn declining_a_claude_sign_in_keeps_a_configured_api_key() {
    let key = [("ANTHROPIC_API_KEY", "test-key")];
    let (code, output) = decline("claude", "anthropic", &key);
    assert!(output.contains("Trust this auth source"), "{output}");
    assert_eq!(code, Some(0), "{output}");
}
