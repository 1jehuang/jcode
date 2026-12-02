// Purpose: Wait for network recovery during a blocking agent turn and report the retry outcome.
use super::*;
use crate::terminal_eprintln as eprintln;

impl Agent {
    pub(in crate::agent) async fn wait_for_network_recovery_blocking(
        &mut self,
        tracker: &mut crate::network_retry::NetworkRecoveryTracker,
        reason: &str,
        error_detail: &str,
        offline_only: bool,
        print_output: bool,
        had_printed_text: bool,
    ) -> NetworkRecoveryAction {
        use crate::network_retry::{NetworkRecoveryOutcome, NetworkWaitNotice};

        let cancel_signal = self.graceful_shutdown.clone();
        let cancel_fut = async move {
            cancel_signal.notified().await;
        };
        tokio::pin!(cancel_fut);

        let session_id = self.session.id.clone();
        let model = self.provider.model();
        let mut printed_notice = false;

        let outcome = tracker
            .wait_for_recovery(
                offline_only,
                cancel_fut,
                |notice| match notice {
                    NetworkWaitNotice::Offline { listener_summary } => {
                        logging::warn(&format!(
                            "Network disconnect during turn for {}: {} ({}). Waiting for connectivity ({}).",
                            session_id, reason, error_detail, listener_summary
                        ));
                        Bus::global().publish(BusEvent::SubagentStatus(SubagentStatus {
                            session_id: session_id.clone(),
                            status: format!("waiting for network ({})", listener_summary),
                            model: Some(model.clone()),
                        }));
                        if print_output && !printed_notice {
                            printed_notice = true;
                            if had_printed_text {
                                eprintln!(
                                    "\n[network disconnected; waiting for connectivity to resume...]"
                                );
                            } else {
                                eprintln!(
                                    "[network disconnected; waiting for connectivity to resume...]"
                                );
                            }
                        }
                    }
                    NetworkWaitNotice::OnlineRetry {
                        attempt,
                        max,
                        delay_secs,
                    } => {
                        logging::warn(&format!(
                            "Transient network error during turn for {}: {} ({}). Retrying in {}s ({}/{}).",
                            session_id, reason, error_detail, delay_secs, attempt, max
                        ));
                        Bus::global().publish(BusEvent::SubagentStatus(SubagentStatus {
                            session_id: session_id.clone(),
                            status: format!("retrying connection ({}/{})", attempt, max),
                            model: Some(model.clone()),
                        }));
                        if print_output && !printed_notice {
                            printed_notice = true;
                            if had_printed_text {
                                eprintln!(
                                    "\n[connection interrupted; retrying in {}s ({}/{})...]",
                                    delay_secs, attempt, max
                                );
                            } else {
                                eprintln!(
                                    "[connection interrupted; retrying in {}s ({}/{})...]",
                                    delay_secs, attempt, max
                                );
                            }
                        }
                    }
                },
                std::time::Duration::from_secs(20),
                || {},
            )
            .await;

        match outcome {
            NetworkRecoveryOutcome::RestoredAfterOffline => {
                logging::info(&format!(
                    "Network connectivity restored for {}; automatically resuming turn",
                    self.session.id
                ));
                if print_output {
                    eprintln!("[network restored; resuming...]");
                }
                NetworkRecoveryAction::Retry
            }
            NetworkRecoveryOutcome::RetryingWhileOnline { attempt, max } => {
                logging::info(&format!(
                    "Retrying turn for {} after transient network error ({}/{})",
                    self.session.id, attempt, max
                ));
                NetworkRecoveryAction::Retry
            }
            NetworkRecoveryOutcome::Cancelled => {
                logging::info(&format!(
                    "Turn cancelled while waiting for network recovery in {}",
                    self.session.id
                ));
                NetworkRecoveryAction::Cancelled
            }
            NetworkRecoveryOutcome::OnlineRetryBudgetExhausted { .. } => {
                NetworkRecoveryAction::GiveUp
            }
        }
    }
}
