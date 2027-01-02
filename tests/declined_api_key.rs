#![cfg(unix)]
//! First start with API keys saved by two other tools, answered on a real terminal.
use std::io::{Read, Write};

#[test]
fn declining_one_api_key_file_still_offers_the_next() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    // Both files hold a Groq key. The pi file also holds a Mistral key, which must not bring a
    // second question for a file the user already declined.
    for (file, keys) in [
        (
            ".local/share/opencode/auth.json",
            serde_json::json!({ "groq": { "type": "api", "key": "test-key" } }),
        ),
        (
            ".pi/agent/auth.json",
            serde_json::json!({
                "groq": { "type": "api_key", "key": "test-key" },
                "mistral": { "type": "api_key", "key": "test-key" }
            }),
        ),
    ] {
        let path = home.join("external").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, keys.to_string()).unwrap();
    }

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
        .args(["--no-update", "model", "list"])
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    // Skip the combined import, decline both files, then leave the login menu.
    master.write_all(b"\nn\nn\nskip\n").unwrap();

    let mut output = Vec::new();
    let mut chunk = [0u8; 4096];
    // Linux reports the closed terminal as an error, macOS as end of file.
    while let Ok(read @ 1..) = master.read(&mut chunk) {
        output.extend_from_slice(&chunk[..read]);
    }
    child.wait().unwrap();
    let output = String::from_utf8_lossy(&output);

    let questions: Vec<_> = output
        .lines()
        .filter(|line| line.contains("credentials from"))
        .collect();
    assert_eq!(questions.len(), 2, "{output}");
    assert!(questions[0].contains("opencode"), "{output}");
    assert!(questions[1].contains(".pi/agent"), "{output}");
}
