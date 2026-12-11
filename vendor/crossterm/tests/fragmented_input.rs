//! Exercise the real process-global reader in isolated controlling terminals.
#![cfg(all(unix, feature = "event-stream", feature = "bracketed-paste"))]

use crossterm::event::{
    self, Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent,
    MouseEventKind,
};
use futures::StreamExt;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const CHILD_MODE: &str = "CROSSTERM_FRAGMENTED_PTY_CHILD";
const FRAGMENT_GAP: Duration = Duration::from_millis(10);

fn expected_events() -> Vec<Event> {
    let mut release = KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    vec![
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 35,
            row: 55,
            modifiers: KeyModifiers::NONE,
        }),
        Event::Key(release),
        Event::Paste("hello [<65;36;56M 🎉".into()),
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
    ]
}

fn ready(index: usize) {
    println!("FRAGMENT_READY_{index}");
    io::stdout().flush().unwrap();
}

#[test]
fn fragmented_input_child() {
    let Ok(mode) = std::env::var(CHILD_MODE) else {
        return;
    };
    crossterm::terminal::enable_raw_mode().unwrap();
    if mode == "async" {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut stream = EventStream::new();
            for (index, expected) in expected_events().into_iter().enumerate() {
                ready(index);
                let actual = tokio::time::timeout(Duration::from_secs(2), stream.next())
                    .await
                    .expect("async reader stalled, including standalone Escape")
                    .expect("event stream ended")
                    .expect("event read failed");
                assert_eq!(actual, expected, "async event {index}");
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(100), stream.next())
                    .await
                    .is_err(),
                "fragment recovery emitted extra events"
            );
        });
    } else {
        assert!(matches!(mode.as_str(), "sync" | "sync-blocking"));
        for (index, expected) in expected_events().into_iter().enumerate() {
            ready(index);
            let deadline = Instant::now() + Duration::from_secs(2);
            // Repeated zero-time polls must retain an ambiguous Escape without
            // blocking or losing it. A later nonblocking drain must deliver it
            // once its deadline expires, even without another byte arriving.
            loop {
                let started = Instant::now();
                let timeout = if mode == "sync" {
                    Duration::ZERO
                } else {
                    Duration::from_millis(250)
                };
                let available = event::poll(timeout).unwrap();
                if mode == "sync" {
                    assert!(
                        started.elapsed() < Duration::from_millis(100),
                        "poll(0) blocked"
                    );
                }
                if available {
                    assert_eq!(event::read().unwrap(), expected, "sync event {index}");
                    break;
                }
                assert!(Instant::now() < deadline, "sync event {index} stalled");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        assert!(
            !event::poll(Duration::from_millis(100)).unwrap(),
            "extra event after recovery"
        );
    }
    println!("FRAGMENT_SUCCESS");
}

struct Reap(Child);
impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_pty(mode: &str) {
    let mut master = -1;
    let mut slave = -1;
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty initializes both descriptors. Mutable pointers satisfy
    // both the macOS and Linux declarations.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        },
        0
    );
    // SAFETY: both descriptors are newly allocated and exclusively owned.
    let mut master = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "fragmented_input_child", "--nocapture"])
        .env(CHILD_MODE, mode)
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    // SAFETY: child-only controlling-terminal setup, without allocations or
    // locks between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::login_tty(libc::STDIN_FILENO) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = Reap(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut output = Vec::new();
    let mut stage = 0;
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "PTY {mode} timeout: {}",
            String::from_utf8_lossy(&output)
        );
        let mut fd = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is live and the poll array has one entry.
        if unsafe { libc::poll(&mut fd, 1, 20) } <= 0 || fd.revents & libc::POLLIN == 0 {
            continue;
        }
        let mut bytes = [0; 4096];
        match master.read(&mut bytes) {
            Ok(len) => output.extend_from_slice(&bytes[..len]),
            Err(error) if error.raw_os_error() == Some(libc::EIO) => continue,
            Err(error) => panic!("PTY read: {error}"),
        }
        let marker = format!("FRAGMENT_READY_{stage}");
        if !output
            .windows(marker.len())
            .any(|window| window == marker.as_bytes())
        {
            continue;
        }
        let fragments: Vec<&[u8]> = match stage {
            0 => vec![b"\x1b", b"[<65;36;56M"],
            1 => vec![b"\x1b", b"[105;1:3u"],
            // Both bracketed-paste delimiters are fragmented immediately after
            // ESC. Report-shaped text inside the paste must remain literal.
            2 => vec![
                b"\x1b",
                b"[200~",
                "hello [<65;36;56M 🎉".as_bytes(),
                b"\x1b",
                b"[201~",
            ],
            3 => vec![b"\x1b"],
            4 => vec![b"z"],
            _ => panic!("unexpected child stage"),
        };
        for (index, fragment) in fragments.iter().enumerate() {
            if index > 0 {
                std::thread::sleep(FRAGMENT_GAP)
            }
            master.write_all(fragment).unwrap();
            master.flush().unwrap();
        }
        stage += 1;
    };
    assert!(
        status.success(),
        "PTY {mode} failed: {}",
        String::from_utf8_lossy(&output)
    );
    assert_eq!(stage, 5, "child did not exercise every case");
}

#[test]
fn async_stream_recovers_fragmented_terminal_input() {
    run_pty("async")
}

#[test]
fn synchronous_poll_recovers_fragmented_terminal_input() {
    run_pty("sync")
}

#[test]
fn blocking_poll_recovers_fragmented_terminal_input() {
    run_pty("sync-blocking")
}
