//! End-to-end PTY check, in a fresh process so crossterm's process-global
//! terminal reader cannot race other unit tests or inherit locked mutexes.

use super::*;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::Stdio;

async fn next_event(events: &mut EventStream) -> Event {
    use futures::StreamExt;
    tokio::time::timeout(Duration::from_secs(10), events.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

#[test]
fn pty_child() {
    let Some(scenario) = jcode_env::var_os("JCODE_TEST_THEME_PTY") else {
        return;
    };
    let buffered = scenario == "buffered";
    crossterm::terminal::enable_raw_mode().unwrap();
    crate::tui::theme_detect::init_interactive_theme_mode();
    assert_eq!(jcode_tui_style::theme_mode(), ThemeMode::Dark);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        if buffered {
            // Simulate a reply queued during app setup. Synchronize on input
            // readiness instead of sleeping or consuming the first event.
            assert!(crossterm::event::poll(Duration::from_secs(5)).unwrap());
        }
        let mut events = EventStream::new();
        if buffered {
            assert_eq!(jcode_tui_style::theme_mode(), ThemeMode::Light);
        }
        assert_eq!(
            next_event(&mut events).await,
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('v'),
                KeyModifiers::CONTROL
            ))
        );
        if buffered {
            assert_eq!(next_event(&mut events).await, Event::Paste("early".into()));
            return;
        }
        assert!(matches!(
            next_event(&mut events).await,
            Event::Resize(80, 24)
        ));
        assert_eq!(jcode_tui_style::theme_mode(), ThemeMode::Light);
        assert_eq!(
            next_event(&mut events).await,
            Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE
            ))
        );
        // The next reply is only sent when the periodic query appears, while
        // the process is otherwise idle. No user message or redraw is needed.
        assert!(matches!(
            next_event(&mut events).await,
            Event::Resize(80, 24)
        ));
        assert_eq!(jcode_tui_style::theme_mode(), ThemeMode::Dark);
        // Terminal paste must remain ordinary input, even when it contains a
        // string resembling a color report.
        assert_eq!(
            next_event(&mut events).await,
            Event::Paste("11;rgb:ff/ff/ff".to_string())
        );
    });
    println!("PTY_THEME_OK");
}

#[test]
fn pty_csi_guard_child() {
    if std::env::var_os("JCODE_TEST_CSI_GUARD_PTY").is_none() {
        return;
    }
    crossterm::terminal::enable_raw_mode().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        crate::tui::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut events = EventStream::new();
        let x = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        let escape = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        // No theme queries here (JCODE_THEME=dark): no synthetic Resize,
        // and a fresh PTY sends no SIGWINCH. The first event the child can
        // see is the `x` written after each swallowed split report.
        println!("JCODE_GUARD_STEP1");
        // A split release report (`ESC` in one write, `[98;1:3u` in the
        // next) surfaces as a Release event (observed by hold-to-talk),
        // never as leaked report bytes or a second press; then `x`.
        assert_eq!(
            next_event(&mut events).await,
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('b'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ))
        );
        assert_eq!(next_event(&mut events).await, x);
        println!("JCODE_GUARD_STEP2");
        // A split SGR click must reconstruct the click, not leak its bytes.
        assert_eq!(
            next_event(&mut events).await,
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 12,
                row: 34,
                modifiers: KeyModifiers::NONE,
            })
        );
        assert_eq!(next_event(&mut events).await, x);
        println!("JCODE_GUARD_STEP3");
        // A split focus report must arrive as a real focus event.
        assert_eq!(next_event(&mut events).await, Event::FocusGained);
        assert_eq!(next_event(&mut events).await, x);
        println!("JCODE_GUARD_STEP4");
        // A doubled escape in one write followed by a headless tail: only `x`.
        assert_eq!(next_event(&mut events).await, x);
        println!("JCODE_GUARD_STEP5");
        // A genuine lone Escape replays after the hold expires.
        assert_eq!(next_event(&mut events).await, escape);
        assert_eq!(next_event(&mut events).await, x);
        println!("JCODE_GUARD_ALL_OK");
    });
}

#[test]
#[allow(clippy::multiple_unsafe_ops_per_block)]
fn live_queries_and_fragmented_color_replies_work_through_crossterm() {
    run_theme_pty("fragmented");
}

#[test]
fn buffered_theme_reply_sets_first_frame_and_preserves_paste() {
    run_theme_pty("buffered");
}

fn run_theme_pty(scenario: &str) {
    let mut master = -1;
    let mut slave = -1;
    // libc declares openpty's termios and winsize parameters as `*mut` on
    // macOS and `*const` on Linux. Mutable pointers satisfy both.
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty initializes both descriptors, with no name or termios.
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
    // SAFETY: these descriptors are newly allocated and exclusively owned.
    let mut master = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    let home = tempfile::tempdir().unwrap();
    let mut command = jcode_env::command(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "tui::terminal_events::pty_tests::pty_child",
            "--nocapture",
        ])
        .env("JCODE_TEST_THEME_PTY", scenario)
        .env("JCODE_HOME", home.path())
        .env("JCODE_THEME", "auto")
        .env_remove("TMUX")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    // SAFETY: child-only controlling-terminal setup immediately before exec.
    // No allocation, locks, or runtime activity occurs in this closure.
    unsafe {
        command.pre_exec(|| {
            if libc::login_tty(libc::STDIN_FILENO) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut output = Vec::new();
    let mut query_count = 0;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("PTY test timed out: {}", String::from_utf8_lossy(&output));
        }
        let mut fd = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd describes the live master, the array length is one.
        if unsafe { libc::poll(&mut fd, 1, 50) } <= 0 || fd.revents & libc::POLLIN == 0 {
            continue;
        }
        let mut bytes = [0; 4096];
        match master.read(&mut bytes) {
            Ok(0) => continue,
            Ok(len) => output.extend_from_slice(&bytes[..len]),
            Err(error) if error.raw_os_error() == Some(libc::EIO) => continue,
            Err(error) => panic!("PTY read failed: {error}"),
        }
        // Match both the live reader's ST and colorsaurus's BEL so a blocking
        // startup probe cannot time out unnoticed before we send the shortcut.
        let count = |query: &[u8]| output.windows(query.len()).filter(|w| *w == query).count();
        let seen = count(b"\x1b]11;?\x1b\\") + count(b"\x1b]11;?\x07");
        if seen > query_count {
            query_count = seen;
            if scenario == "buffered" {
                master
                    .write_all(b"\x1b]11;rgb:ffff/ffff/ffff\x07\x16\x1b[200~early\x1b[201~")
                    .unwrap();
            } else if seen == 1 {
                // Ctrl+V first (the child asserts it as the opening event),
                // then split every byte, including immediately after ESC. The
                // introducer (through "11;rgb:") arrives at 100 ms gaps so the
                // whole prefix spans a second, well past the 250 ms stray
                // timeout, while every single gap stays under it: expiry must
                // measure inactivity (last held byte), not total duration.
                // Regression: an expiry clocked from the first held byte
                // replays this prefix as ordinary keys before it completes.
                for (index, byte) in b"\x16\x1b]11;rgb:ffff/ffff/ffff\x1b\\x".iter().enumerate() {
                    master.write_all(&[*byte]).unwrap();
                    master.flush().unwrap();
                    let gap = if index < 10 { 100 } else { 20 };
                    std::thread::sleep(Duration::from_millis(gap));
                }
            } else if seen == 2 {
                master
                    .write_all(b"\x1b]11;rgb:0000/0000/0000\x07\x1b[200~11;rgb:ff/ff/ff\x1b[201~")
                    .unwrap();
                master.flush().unwrap();
            }
        }
    };
    assert!(
        status.success(),
        "PTY child failed: {}",
        String::from_utf8_lossy(&output)
    );
    if scenario == "buffered" {
        assert_eq!(query_count, 1);
    } else {
        assert!(query_count >= 2, "periodic query was not emitted");
    }
}

/// Read from the PTY master until `marker` appears, or fail the test.
fn await_marker(output: &mut Vec<u8>, master: &mut std::fs::File, marker: &str, deadline: Instant) {
    let marker = marker.as_bytes();
    while !output.windows(marker.len()).any(|window| window == marker) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}: {}",
            String::from_utf8_lossy(marker),
            String::from_utf8_lossy(output)
        );
        let mut fd = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd describes the live master, the array length is one.
        if unsafe { libc::poll(&mut fd, 1, 50) } <= 0 || fd.revents & libc::POLLIN == 0 {
            continue;
        }
        let mut bytes = [0; 4096];
        match master.read(&mut bytes) {
            Ok(0) => continue,
            Ok(len) => output.extend_from_slice(&bytes[..len]),
            Err(error) if error.raw_os_error() == Some(libc::EIO) => continue,
            Err(error) => panic!("PTY read failed: {error}"),
        }
    }
}

/// Write each chunk as its own write() with the #2140 split pacing.
fn feed_chunks(master: &mut std::fs::File, chunks: &[&[u8]], gap: Duration) {
    for chunk in chunks {
        master.write_all(chunk).unwrap();
        master.flush().unwrap();
        std::thread::sleep(gap);
    }
}

#[test]
fn split_csi_reports_never_reach_the_composer_through_crossterm() {
    let mut master = -1;
    let mut slave = -1;
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty initializes both descriptors, with no name or termios.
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
    // SAFETY: these descriptors are newly allocated and exclusively owned.
    let mut master = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    let mut command = jcode_env::command(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "tui::terminal_events::pty_tests::pty_csi_guard_child",
            "--nocapture",
        ])
        .env("JCODE_TEST_CSI_GUARD_PTY", "1")
        .env("JCODE_THEME", "dark")
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    // SAFETY: child-only controlling-terminal setup immediately before exec.
    unsafe {
        command.pre_exec(|| {
            if libc::login_tty(libc::STDIN_FILENO) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut output = Vec::new();

    await_marker(&mut output, &mut master, "JCODE_GUARD_STEP1", deadline);
    feed_chunks(
        &mut master,
        &[b"\x1b", b"[98;1:3u", b"x"],
        Duration::from_millis(25),
    );
    await_marker(&mut output, &mut master, "JCODE_GUARD_STEP2", deadline);
    feed_chunks(
        &mut master,
        &[b"\x1b", b"[<0;13;35M", b"x"],
        Duration::from_millis(25),
    );
    await_marker(&mut output, &mut master, "JCODE_GUARD_STEP3", deadline);
    feed_chunks(
        &mut master,
        &[b"\x1b", b"[I", b"x"],
        Duration::from_millis(25),
    );
    await_marker(&mut output, &mut master, "JCODE_GUARD_STEP4", deadline);
    feed_chunks(
        &mut master,
        &[b"\x1b\x1b", b"[;23M", b"x"],
        Duration::from_millis(25),
    );
    await_marker(&mut output, &mut master, "JCODE_GUARD_STEP5", deadline);
    feed_chunks(&mut master, &[b"\x1b", b"x"], Duration::from_millis(120));
    await_marker(&mut output, &mut master, "JCODE_GUARD_ALL_OK", deadline);

    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "guard child failed: {}",
        String::from_utf8_lossy(&output)
    );
}
