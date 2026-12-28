//! Explicit Ctrl+C for a one-shot serverless run. Neither a stream failure
//! nor dropping the run is evidence that the user pressed Stop.
use crate::agent::{Agent, InterruptSignal};
use crate::network_retry::HostedTurnStop;
use crate::turn_cancel_registry::remote;
use std::io;

// This agent runs in-process. There is no daemon left to deliver Stop
// after Ctrl+C tears down the one-shot client's Tokio runtime.
pub(super) fn hosted_context(agent: &Agent, provider: &str) -> Option<(String, InterruptSignal)> {
    (provider == "serverless").then(|| {
        (
            agent.session_id().to_owned(),
            agent.graceful_shutdown_signal(),
        )
    })
}

pub(super) enum Exit {
    Finished(anyhow::Result<()>),
    Interrupted { accepted: bool },
}

pub(super) async fn until_stop(
    session: &str,
    shutdown: InterruptSignal,
    run: impl Future<Output = anyhow::Result<()>>,
    mut ctrl_c: impl AsyncFnMut() -> io::Result<()>,
) -> Exit {
    // Keep the stream and its turn-specific callback alive across Stop, but
    // never poll the auto-poke loop again after the interrupt wins.
    tokio::pin!(run);
    tokio::select! {
        biased;
        Ok(()) = ctrl_c() => {}
        result = &mut run => return Exit::Finished(result),
    }
    // As for interactive Stop, block late submissions before taking the
    // callback snapshot. A second interrupt can abandon the wait, not resend.
    shutdown.fire();
    let accepted = tokio::select! {
        biased;
        accepted = remote::fire_and_wait(session) => accepted,
        Ok(()) = ctrl_c() => false,
    };
    Exit::Interrupted { accepted }
}

pub(super) fn exit(session: &str, ndjson: bool, accepted: bool) -> ! {
    // HTTP 202 acknowledges Stop, not a rollback or a terminal tool receipt.
    let message = if accepted {
        "Interrupted. The gateway accepted the stop request. Check the workspace for changes before repeating any work.".to_owned()
    } else {
        format!(
            "{} Could not confirm the remote stop. Check the session and workspace before repeating any work.",
            HostedTurnStop::Unknown.marker()
        )
    };
    if ndjson
        && super::write_json_line(
            &mut io::stdout().lock(),
            &serde_json::json!({
                "type": "interrupted", "session_id": session, "message": message,
                "stop_accepted": accepted,
            }),
        )
        .is_err()
    {
        // A closed output pipe must not replace the interrupt exit status.
        crate::logging::debug("Could not write the NDJSON interrupt notice");
    }
    eprintln!("{message}");
    std::process::exit(130)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn ctrl_c_fires_before_dropping_the_turn_and_never_polls_a_follow_up() {
        let session = "cli_stop_in_flight";
        let shutdown = InterruptSignal::new();
        let started = tokio::sync::Notify::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let run = async {
            let signal = shutdown.clone();
            let count = calls.clone();
            let _guard = remote::register(
                session,
                Arc::new(move || {
                    assert!(signal.is_set());
                    count.fetch_add(1, Ordering::Relaxed);
                }),
            );
            started.notify_one();
            tokio::task::yield_now().await;
            panic!("polled continuation after Ctrl+C");
        };
        let exit = until_stop(session, shutdown.clone(), run, async || {
            started.notified().await;
            Ok(())
        })
        .await;
        // A local callback alone is not an acknowledgement from the gateway.
        assert!(matches!(exit, Exit::Interrupted { accepted: false }));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn failed_listener_and_lost_reply_are_not_stop_requests() {
        let session = "cli_stop_no_signal";
        let shutdown = InterruptSignal::new();
        let _guard = remote::register(session, Arc::new(|| panic!("unexpected Stop")));
        let exit = until_stop(
            session,
            shutdown.clone(),
            async { anyhow::bail!(HostedTurnStop::Unknown.marker()) },
            async || Err(io::Error::other("listener unavailable")),
        )
        .await;
        let Exit::Finished(Err(error)) = exit else {
            panic!("lost original error")
        };
        assert_eq!(error.to_string(), HostedTurnStop::Unknown.marker());
        assert!(!shutdown.is_set());
    }

    #[tokio::test]
    async fn interrupt_before_start_does_not_poll_the_run_or_claim_acceptance() {
        let exit = until_stop(
            "cli_stop_early",
            InterruptSignal::new(),
            async { panic!("started work after interrupt") },
            async || Ok(()),
        )
        .await;
        assert!(matches!(exit, Exit::Interrupted { accepted: false }));
    }
}
