#![cfg(unix)]

use jcode_base::companion_client::{CompanionRequest, request_at};
use jcode_companion::{CompanionOptions, run};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

// Keep this in its own test binary: the real signal handlers and environment
// overlay are process-wide. No signal is sent to an existing companion.
#[tokio::test]
async fn unix_socket_lifetime() {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let runtime = root.path().join("run");
    let socket = runtime.join("companion.sock");
    jcode_env::set_var("JCODE_HOME", root.path());
    jcode_env::set_var("TMPDIR", root.path());
    jcode_env::set_var("JCODE_RUNTIME_DIR", &runtime);
    jcode_env::set_var("JCODE_TEST_SESSION", "1");
    jcode_env::set_var("JCODE_COMPANION_SOCKET", &socket);

    // Exercise both the periodic ownership check and shutdown before the next tick.
    for (replace, signal) in [
        (false, None),
        (true, None),
        (true, Some("-INT")),
        (false, Some("-TERM")),
    ] {
        let server = run(CompanionOptions {
            socket: socket.clone(),
            voice: false,
            browser_updates: false,
            lid: false,
            ..Default::default()
        });
        tokio::pin!(server);
        // The interval fires immediately on startup. A healthy listener must
        // survive it and continue answering, even with no desktop features.
        assert!(
            tokio::time::timeout(Duration::from_millis(25), &mut server)
                .await
                .is_err()
        );
        let path = socket.clone();
        let status = tokio::task::spawn_blocking(move || {
            request_at(&path, &CompanionRequest::Status, Duration::from_secs(2))
        });
        tokio::select! {
            result = &mut server => panic!("companion exited early: {result:?}"),
            response = status => assert!(response.unwrap().unwrap().ok),
        }

        let successor = replace.then(|| {
            let next = runtime.join("next.sock");
            let listener = UnixListener::bind(&next).unwrap();
            std::fs::rename(next, &socket).unwrap();
            listener
        });
        if let Some(signal) = signal {
            let status = jcode_env::command("kill")
                .arg(signal)
                .arg(std::process::id().to_string())
                .status()
                .unwrap();
            assert!(status.success());
        } else if !replace {
            std::fs::remove_dir_all(&runtime).unwrap();
        }

        let deadline = Duration::from_secs(if signal.is_some() { 2 } else { 10 });
        tokio::time::timeout(deadline, server)
            .await
            .expect("companion did not exit")
            .unwrap();
        if let Some(listener) = successor {
            let _client = UnixStream::connect(&socket).unwrap();
            listener.set_nonblocking(true).unwrap();
            listener.accept().expect("replacement listener was lost");
            std::fs::remove_file(&socket).unwrap();
        } else {
            assert!(!socket.exists());
        }
    }
}
