use super::*;

/// Wait for the next local client. A failed accept is usually a short lack of
/// file handles, and giving up would stop every later reconnect.
pub(super) async fn next_client(listener: &UnixListener) -> UnixStream {
    let mut failures = 0u32;
    loop {
        match listener.accept().await {
            Ok((stream, _)) => return stream,
            Err(error) => {
                failures = failures.saturating_add(1);
                if failures.is_power_of_two() {
                    crate::logging::warn(&format!(
                        "Native SSH could not accept a local client (attempt {failures}): {error}"
                    ));
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accept_errors_do_not_end_the_reconnect_loop() {
        // accept() always fails on a socket that is not listening.
        let (socket, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(peer);
        socket.set_nonblocking(true).unwrap();
        let listener = UnixListener::from_std(std::os::fd::OwnedFd::from(socket).into()).unwrap();
        let (stop, stopped) = watch::channel(false);
        let mut manager = tokio::spawn(accept_connections(
            listener,
            SshOptions::new("unused.invalid", "jcode").unwrap(),
            stopped,
            None,
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut manager)
                .await
                .is_err(),
            "one failed accept must not end the loop"
        );
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(3), manager)
            .await
            .unwrap()
            .unwrap();
    }
}
