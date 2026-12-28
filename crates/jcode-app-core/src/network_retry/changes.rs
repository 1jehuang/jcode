//! An interface change is a hint to check the real endpoint, not proof that
//! it is up. Keep one listener for the outage, including between probes.
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

#[derive(Default)]
pub struct NetworkChanges {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    monitor: Monitor,
}

impl NetworkChanges {
    pub fn new() -> Self {
        Self::default()
    }

    /// True on a link, address or route hint. False only at the fallback
    /// deadline, including when the monitor is unavailable or exits early.
    pub async fn wait(&mut self, delay: Duration) -> bool {
        #[cfg(test)]
        if let Some(hooks) = super::test_hooks::current_hooks() {
            tokio::task::yield_now().await;
            return (hooks.wait)(delay).await;
        }
        let deadline = Instant::now() + delay;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if matches!(
            tokio::time::timeout_at(deadline, self.monitor.changed()).await,
            Ok(true)
        ) {
            return true;
        }
        sleep_until(deadline).await;
        false
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Default)]
enum Monitor {
    #[default]
    Idle,
    Listening(tokio::process::Child, Option<Instant>),
    Unavailable,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Monitor {
    fn start() -> Self {
        use std::process::Stdio;
        // Unit tests use explicit events, never the machine's network state.
        if cfg!(test) {
            return Self::Unavailable;
        }
        #[cfg(target_os = "linux")]
        let (program, args) = ("ip", &["monitor", "link", "address", "route"][..]);
        #[cfg(target_os = "macos")]
        let (program, args) = ("route", &["-n", "monitor"][..]);
        match jcode_env::tokio_command(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => Self::Listening(child, None),
            Err(_) => Self::Unavailable,
        }
    }

    async fn changed(&mut self) -> bool {
        use tokio::io::AsyncReadExt;
        if matches!(self, Self::Idle) {
            *self = Self::start();
        }
        let Self::Listening(child, next) = self else {
            return false;
        };
        // A single Wi-Fi roam can report many routes. Wake on its first
        // byte, then drain bursts together, at most once per second.
        if let Some(at) = *next {
            sleep_until(at).await;
        }
        let mut bytes = [0; 4096];
        if let Some(stdout) = child.stdout.as_mut()
            && matches!(stdout.read(&mut bytes).await, Ok(n) if n > 0)
        {
            *next = Some(Instant::now() + Duration::from_secs(1));
            return true;
        }
        *self = Self::Unavailable;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn missing_listener_preserves_each_deadline() {
        let mut changes = NetworkChanges::new();
        let start = Instant::now();
        for seconds in [2, 4, 8] {
            assert!(!changes.wait(Duration::from_secs(seconds)).await);
        }
        assert_eq!(start.elapsed(), Duration::from_secs(14));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn one_listener_spans_timer_wakes_and_eof_is_not_a_hint() {
        use std::process::Stdio;
        use tokio::io::AsyncWriteExt;
        let mut child = jcode_env::tokio_command("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut changes = NetworkChanges {
            monitor: Monitor::Listening(child, None),
        };
        assert!(!changes.wait(Duration::from_millis(10)).await);
        input.write_all(b"route\nlink\n").await.unwrap();
        assert!(changes.wait(Duration::from_secs(2)).await);
        input.write_all(b"address\n").await.unwrap();
        let start = Instant::now();
        assert!(changes.wait(Duration::from_secs(2)).await);
        assert!(start.elapsed() >= Duration::from_millis(900));
        drop(input);
        let start = Instant::now();
        assert!(!changes.wait(Duration::from_millis(1100)).await);
        assert!(start.elapsed() >= Duration::from_millis(1100));
        assert!(matches!(changes.monitor, Monitor::Unavailable));
    }
}
