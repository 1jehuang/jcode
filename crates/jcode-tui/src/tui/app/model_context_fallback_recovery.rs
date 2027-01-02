//! Provider fallback and context recovery.

use super::*;
use crate::auth::account_pool::{failover_provider_family, fallback_pool_identity};

fn hosted_unknown_notice(reason: &str) -> Option<&'static str> {
    use crate::network_retry::{HostedTurnStop::Unknown, hosted_turn_stop};
    use crate::serverless_client::{UNKNOWN_TOOL_OUTCOME, UNVERIFIED};
    if let Some(notice) = hosted_input::busy_notice(reason) {
        return Some(notice);
    }
    let message = reason.trim();
    match message.strip_prefix("Stream error: ").unwrap_or(message) {
        UNVERIFIED => Some("Last turn unverified. Reopen the original chat. Nothing resent."),
        UNKNOWN_TOOL_OUTCOME => {
            Some("No tool result. Check the original workspace before continuing.")
        }
        _ if hosted_result_unconfirmed(reason) => Some(
            "Could not confirm the hosted turn’s result. It may still be running or already finished. Check the session before resending. Jcode did not resend your prompt.",
        ),
        // Only a local receipt can supply an acknowledgement command.
        _ if message.contains("/acknowledge-turn")
            && matches!(hosted_turn_stop(message), Some(Unknown)) =>
        {
            Some("Turn outcome unknown. Check the workspace and reopen the original chat.")
        }
        _ => None,
    }
}

// Older daemons append transport details, including private session URLs.
// Match only result transport failures, not uncertain tool receipts.
fn hosted_result_unconfirmed(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    !lower.contains("tool outcome unknown")
        && lower
            .split_once(crate::network_retry::HostedTurnStop::Unknown.marker())
            .is_some_and(|(_, detail)| {
                let detail = detail.trim_start();
                detail.starts_with("could not verify original turn result")
                    || detail.starts_with("turn stream interrupted")
                    || detail.starts_with("turn stream ended without a result")
            })
}

impl App {
    fn exhausted_during_turn(&self, method: &str) -> bool {
        jcode_provider_core::route_pool_key(method).is_some_and(|key| {
            self.automatic_failover_targets
                .iter()
                .any(|attempt| attempt.exhausted_account.as_ref() == Some(&key))
        })
    }

    fn failover_countdown_message(to_label: &str) -> String {
        format!("↪ Switching to {to_label} in 3s. Esc to cancel.")
    }

    fn failover_switching_message(to_label: &str) -> String {
        format!("↪ Switching to {to_label} and retrying.")
    }

    pub(in super::super) const HOSTED_QUOTA_NOTICE: &str = concat!(
        "Jcode received your message, but this account is out of quota. ",
        "Check /account for the reset or use /model to choose a different account, not just a different model."
    );
    pub(in super::super) const HOSTED_COMMITTED_QUOTA_NOTICE: &str = concat!(
        "This account ran out of quota after the turn made progress. ",
        "Check completed tools before continuing. Jcode did not resend the prompt."
    );
    const ACCOUNT_RETRY_TITLE: &str = "Account failover";

    fn failover_notice_index(&self, matches: impl Fn(&DisplayMessage) -> bool) -> Option<usize> {
        self.display_messages
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, message)| message.role != "user")
            .find_map(|(idx, message)| {
                (message.role == "system" && matches(message)).then_some(idx)
            })
    }

    /// Return the position of the switch so notices arriving during the
    /// acknowledgement wait cannot be mistaken for its original cause.
    pub(super) fn remove_failover_switching_message(&mut self) -> usize {
        if let Some(idx) = self.failover_notice_index(|message| {
            message.content.starts_with("↪ Switching to ")
                && message.content.ends_with(" and retrying.")
        }) {
            self.remove_display_message(idx);
            return idx;
        }
        self.display_messages.len()
    }

    /// Fold only the spent account's error into the switch notice.
    fn take_failover_cause(&mut self) -> &'static str {
        let end = self.remove_failover_switching_message();
        if self.display_messages[..end].last().is_some_and(|message| {
            message.role == "error"
                && (message.content == Self::HOSTED_QUOTA_NOTICE
                    || jcode_provider_core::is_definitive_usage_exhaustion(&message.content))
        }) {
            self.remove_display_message(end - 1);
            "Usage limit reached. "
        } else {
            ""
        }
    }

    pub(in super::super) fn confirmed_failover_message(
        &mut self,
        model: &str,
        suffix: &str,
    ) -> String {
        let cause = self.take_failover_cause();
        format!("✓ {cause}Switched to model: {model}{suffix}. Retrying.")
    }

    pub(in super::super) fn confirm_serverless_account_failover(&mut self, account: &str) {
        let cause = self.take_failover_cause();
        self.push_display_message(
            DisplayMessage::system(format!("✓ {cause}Switched to account {account}."))
                .with_title(Self::ACCOUNT_RETRY_TITLE),
        );
    }

    /// Only report retrying after the transport accepted the resend. Consume
    /// the marker once so a later manual resend still gets its own notice.
    pub(in super::super) fn finish_account_retry_notice(&mut self, sent: bool) -> bool {
        if !self.is_serverless_session() || self.automatic_failover_targets.is_empty() {
            return false;
        }
        let Some(idx) = self.failover_notice_index(|message| {
            message.title.as_deref() == Some(Self::ACCOUNT_RETRY_TITLE)
        }) else {
            return false;
        };
        let mut content = self.display_messages[idx].content.clone();
        if sent {
            content.push_str(" Retrying.");
        }
        self.replace_display_message_title_and_content(idx, None, content)
    }

    /// The countdown line is only meaningful while the countdown runs. Once the
    /// switch happens (or is canceled), drop it so the transcript keeps just the
    /// outcome rather than how long we waited.
    pub(super) fn remove_failover_countdown_message(&mut self, to_label: &str) {
        let countdown = Self::failover_countdown_message(to_label);
        if let Some(idx) = self
            .display_messages
            .iter()
            .rposition(|message| message.role == "system" && message.content == countdown)
        {
            self.remove_display_message(idx);
        }
    }

    /// History names the transport (`serverless`), not the provider family.
    /// A new TUI session stub may not have any route yet. Without the live
    /// label the first pooled login can be offered as its own replacement.
    fn fallback_source_method(&self, model: &str) -> String {
        use jcode_provider_core::ResolvedCredential;
        if self.is_remote
            && self.is_serverless_session()
            && !self.remote_session_facts_provisional
            && let Some(family @ ("openai" | "claude")) = self.hosted_family(Some(model))
        {
            let (credential, label) = self.hosted_fallback_account();
            match credential {
                Some(ResolvedCredential::Oauth) => {
                    if let Some(label) = label {
                        let method = format!("{family}-oauth@{label}");
                        if jcode_provider_core::oauth_account_label(&method).is_some() {
                            return method;
                        }
                    }
                }
                Some(ResolvedCredential::ApiKey) => return format!("{family}-api"),
                _ => {}
            }
        }
        self.current_route_api_method().unwrap_or_default()
    }

    /// Native providers report their own family. A relay reports the
    /// transport instead, so consult the serving account's method there.
    pub(super) fn same_provider_failover_target(&self, target: &str) -> bool {
        let source =
            failover_provider_family(&self.current_provider_label_for_fallback()).or_else(|| {
                failover_provider_family(
                    &self.fallback_source_method(&self.current_model_for_fallback()),
                )
            });
        source.is_some() && source == failover_provider_family(target)
    }

    /// Keep the actionable cause visible without dumping nested transport errors
    /// or repeated request/configuration advice into the transcript.
    pub(in super::super) fn compact_provider_failure(reason: &str) -> String {
        if crate::network_retry::serverless_upload_exhausted(reason) {
            return crate::network_retry::SERVERLESS_UPLOAD_EXHAUSTED.into();
        }
        if crate::network_retry::committed_hosted_quota_error(reason) {
            return Self::HOSTED_COMMITTED_QUOTA_NOTICE.into();
        }
        if let Some(notice) = hosted_unknown_notice(reason) {
            return notice.into();
        }
        if let Some(notice) = Self::hosted_cause_notice(reason) {
            return notice;
        }
        let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        let compact = reason.find('{').and_then(|start| {
            let mut values = serde_json::Deserializer::from_str(&reason[start..])
                .into_iter::<serde_json::Value>();
            let value = match values.next()? {
                Ok(value) => value,
                Err(error) => {
                    crate::logging::debug(&format!("Provider failure body is not JSON: {error}"));
                    return None;
                }
            };
            let message = value
                .pointer("/error/message")
                .or_else(|| value.get("message"))
                .and_then(serde_json::Value::as_str)?;
            Some(format!("{}{}", &reason[..start], message))
        });
        crate::util::truncate_str(compact.as_deref().unwrap_or(&reason), 240).to_string()
    }

    pub(in super::super) fn hosted_cause_notice(error: &str) -> Option<String> {
        use crate::network_retry::{HostedTurnStop::*, hosted_turn_stop};
        // Already actionable client notices (such as an unsent draft) keep
        // their exact wording. Only compact a real gateway envelope.
        jcode_provider_core::recovery::hosted_turn_status(error)?;
        let cause = jcode_provider_core::recovery::hosted_cause(error)?;
        let receipt = match hosted_turn_stop(error) {
            Some(Unknown | Cancelled) => return None,
            Some(CommittedWork) => {
                " The turn made progress. Check completed tools before continuing. Jcode did not resend the prompt."
            }
            Some(RetryBudget) | None => "",
        };
        Some(format!("{} {}{receipt}", cause.summary(), cause.action()))
    }

    /// Stop this dispatch, not the user's poke preference for future turns.
    pub(in super::super) fn stop_turn_resend(&mut self) {
        self.cancel_pending_provider_failover("Automatic resend stopped");
        self.clear_pending_fallback_offer();
        self.restore_terminal_remote_retry_input();
        self.clear_pending_remote_retry();
        self.stop_timed_loop();
        self.overnight_auto_poke = None;
        crate::tui::app::commands::clear_queued_poke_messages(self);
    }

    /// A terminal receipt outranks any quota or connection error in its detail.
    /// A missing vault login also stops resubmission, without a turn receipt.
    pub(in super::super) fn stop_hosted_resend(
        &mut self,
        stop: Option<crate::network_retry::HostedTurnStop>,
        cause: &str,
        unknown_explained: bool,
    ) {
        use crate::network_retry::{HostedTurnStop::*, SERVERLESS_RECONNECT_EXHAUSTED};
        let upload_timeout = crate::network_retry::serverless_upload_exhausted(cause);
        // Normal restoration puts the submitted prompt back in an empty
        // composer. Never attach its images to a newer draft. Queued sends
        // also need the held-input path because they are marked as system.
        if upload_timeout
            && self.is_serverless_session()
            && let Some(pending) = self.rate_limit_pending_message.as_mut()
            && (pending.is_system || !self.input.is_empty() || !self.pending_images.is_empty())
        {
            if !pending.is_system
                && let Some(raw) = self.last_submitted_input.take()
            {
                pending.content = raw;
            }
            self.hold_hosted_sends(true);
        }
        self.stop_turn_resend();
        if !matches!(stop, Some(RetryBudget | CommittedWork)) {
            crate::tui::app::commands::disable_auto_poke(self);
        }
        let notice = match stop {
            // The compact notice already explains the completed work.
            Some(CommittedWork)
                if crate::network_retry::committed_hosted_quota_error(cause)
                    || Self::hosted_cause_notice(cause).is_some() =>
            {
                return;
            }
            Some(CommittedWork) => {
                "The turn made progress. Check completed tools before continuing. The original prompt was not resent."
            }
            // The error already explains that the turn was never submitted.
            Some(RetryBudget)
                if upload_timeout || cause.contains(SERVERLESS_RECONNECT_EXHAUSTED) =>
            {
                return;
            }
            Some(RetryBudget) => {
                "The runtime retried the provider. Check completed tools before resending the turn."
            }
            // The local receipt or compact error already explains the stop.
            Some(Unknown) if unknown_explained || hosted_unknown_notice(cause).is_some() => return,
            Some(Unknown) => {
                "The action may still be running or may have completed. Check the session and verify its effects before resending. Nothing was retried automatically."
            }
            Some(Cancelled) | None => return,
        };
        self.push_display_message(DisplayMessage::system(notice.to_string()));
    }

    /// The relay names the rejected selection, not a serving credential. Never
    /// promote it to the header or infer permission to leave it from the pool.
    pub(in super::super) fn offer_pinned_quota_retry(
        &mut self,
        source: &str,
        cause: &str,
        payload: Option<super::super::FallbackResendPayload>,
    ) {
        self.stop_turn_resend();
        crate::tui::app::commands::disable_auto_poke(self);
        let pool = crate::auth::account_pool::AccountPool::load();
        let pooled = jcode_provider_core::route_pool_key(source)
            .is_some_and(|key| pool.is_member(&key, true));
        let hint = if pooled
            && crate::config::Config::load()
                .provider
                .same_provider_account_failover
        {
            "Use /model auto-account to allow approved logins for this chat, or choose one with /model."
        } else {
            "Choose a different login with /model or check /account for reset times."
        };
        self.push_turn_notice(
            DisplayMessage::error(format!(
                "The login pinned to this chat is out of quota. {hint}"
            )),
            cause,
        );

        // An observer, old catalog, or system wake has no user request to retry.
        let Some(payload) = payload.filter(|p| !p.is_system) else {
            return;
        };
        let Some(model) = self.remote_provider_model.as_deref() else {
            return;
        };
        let routes = &self.remote_model_options;
        let ranked = jcode_provider_core::rank_fallback_routes(
            routes,
            model,
            "serverless",
            source,
            crate::provider::FallbackPickOptions {
                credential_failure: true,
            },
            &pool.ordered_members(),
        );
        let Some((selection, target_label)) = ranked
            .into_iter()
            .map(|i| &routes[i])
            .filter(|route| {
                route.model == model
                    && route.api_method != source
                    && route.api_method.split_once('@').map(|p| p.0)
                        == source.split_once('@').map(|p| p.0)
                    && !self.exhausted_during_turn(&route.api_method)
            })
            .map(crate::provider::RouteSelection::from_model_route)
            .find_map(|selection| {
                let account = selection.account_label()?;
                if !crate::provider::MultiProvider::is_failover_route_pool_approved(
                    &selection.routed_model_spec(),
                ) {
                    return None;
                }
                let target_label = format!("{} on {account}", selection.model);
                Some((selection, target_label))
            })
        else {
            return;
        };
        self.offer_manual_fallback(selection, target_label, source.into(), Some(payload));
    }

    /// [`Self::offer_fallback_after_error`] with an explicitly captured resend
    /// payload, for callers whose error-cleanup already cleared the pending
    /// retry slot before the offer could be armed.
    pub(in super::super) fn offer_fallback_after_error_with_payload(
        &mut self,
        error: &str,
        remote_resend: Option<super::super::FallbackResendPayload>,
    ) -> bool {
        // Never compete with the automatic countdown switcher. A migration
        // lease block is not a provider failure: switching model cannot help.
        if crate::network_retry::hosted_turn_stop(error).is_some()
            || self.pending_provider_failover.is_some()
            || self.automatic_failover_stopped
            || self.pending_automatic_failover_route.is_some()
            || self.pending_automatic_failover_request_id.is_some()
            || error.contains("Session is not runnable here")
            // Serverless vault misses are not model failures: every model
            // switch still routes through the same stale vault and fails
            // identically, so a Ctrl+Y offer only loops.
            || error.contains("selected account is missing from the cloud vault")
        {
            return false;
        }
        let mut routes = self.fallback_candidate_routes();
        // A model-scoped OpenRouter cooldown leaves sibling models usable, but a
        // cooled model must not be offered as the fallback target.
        routes.retain(|route| {
            let is_openrouter = route.api_method.eq_ignore_ascii_case("openrouter")
                || route.provider.to_ascii_lowercase().contains("openrouter");
            !(is_openrouter
                && crate::provider::models::openrouter_model_cooldown(&route.model).is_some())
        });
        if self.is_serverless_session() && !self.automatic_failover_targets.is_empty() {
            // Filter before ranking, so a spent first choice cannot hide a
            // healthy third account, even under a different model name.
            routes.retain(|route| !self.exhausted_during_turn(&route.api_method));
        }
        let current_model = self.current_model_for_fallback();
        let current_provider = self.current_provider_label_for_fallback();
        let current_api_method = self.fallback_source_method(&current_model);
        let relay = self.is_serverless_session();

        // A credential failure (expired OAuth session, failed token refresh,
        // broken API key) breaks every route behind that credential, so widen
        // the exclusion set: offering a sibling model on the same broken
        // credential would fail identically.
        let failover_decision = jcode_provider_core::classify_failover_error_message(error);
        let model_only = crate::provider::models::is_openrouter_model_cooldown(error)
            || crate::provider::models::is_openrouter_upstream_limit(error);
        let options = crate::provider::FallbackPickOptions {
            credential_failure: crate::provider::error_looks_like_credential_failure(error)
                || (!model_only && failover_decision.should_mark_provider_unavailable())
                || crate::provider::parse_failover_prompt_message(error).is_some(),
        };
        // Antigravity reports its official ACP transport as "acp"; the
        // provider-aware identity keeps it on the `antigravity` pool member so
        // a quota-exhausted source never treats its own sibling models as a
        // different account and fails over to them.
        let source_identity = fallback_pool_identity(&current_api_method, &current_provider);
        if !self.is_remote
            && !model_only
            && failover_decision.should_mark_provider_unavailable()
            && let Some((key, _)) = source_identity.as_ref()
        {
            if let Some((provider, label)) = key.split_once(':') {
                crate::provider::models::record_provider_unavailable_for_account_label(
                    provider,
                    Some(label),
                    error,
                );
            } else {
                crate::provider::models::record_provider_unavailable_for_account_label(
                    key, None, error,
                );
            }
        }
        if routes.is_empty() {
            return false;
        }
        let pool = crate::auth::account_pool::AccountPool::load();
        let source_is_pooled = match source_identity.as_ref() {
            Some((key, default)) => pool.is_member(key, *default),
            // An unlabeled OAuth source (e.g. a remote session that does not
            // know the account label) is still a subscription login, which is
            // pooled by default. Treat it as pooled unless every account of
            // that provider was excluded, so failover is automatic instead of
            // falling back to a manual Ctrl+Y offer.
            None => {
                let prefix = match current_api_method.as_str() {
                    "claude-oauth" => Some("claude:"),
                    "openai-oauth" => Some("openai:"),
                    _ => None,
                };
                prefix.is_some_and(|prefix| {
                    if relay {
                        // The daemon also fails closed when a legacy source
                        // could be the excluded account.
                        return !pool.excluded.iter().any(|key| {
                            key == prefix.trim_end_matches(':') || key.starts_with(prefix)
                        });
                    }
                    let excluded_all = !pool.excluded.is_empty()
                        && pool.excluded.iter().any(|key| key.starts_with(prefix))
                        && !pool.members.iter().any(|key| key.starts_with(prefix));
                    !excluded_all
                })
            }
        };
        let config = crate::config::Config::load().provider;
        let eligibility = jcode_provider_core::AutomaticFailoverEligibility {
            automatic_consent: config.cross_provider_failover
                == crate::config::CrossProviderFailoverMode::Countdown,
            // A source whose credential is broken cannot serve the turn at all,
            // so leaving it needs no opt-in. Otherwise an automatic switch into
            // a non-pooled route (e.g. Cursor with an expired login) stalled on
            // a manual Ctrl+Y offer instead of continuing to the next route.
            // Targets must still be pool-approved below.
            // The serverless daemon must verify both ends even on a 429.
            source_pool_member: source_is_pooled || (!relay && options.credential_failure),
            // Evaluate the target independently after ranking. This initial
            // gate only decides whether automatic candidates can be offered.
            target_pool_approved: true,
        };
        let automatic = crate::provider::parse_failover_prompt_message(error).is_none()
            && (options.credential_failure || failover_decision.should_failover())
            && !crate::tui::is_ssh_remote()
            && eligibility.allowed();
        // One shared ranking for both the automatic and manual paths: pool
        // order, then newest generation, then affinity.
        let ranked = jcode_provider_core::rank_fallback_routes(
            &routes,
            &current_model,
            &current_provider,
            &current_api_method,
            options,
            &pool.ordered_route_members(&routes),
        );
        if automatic {
            // Never let an excluded preferred route hide an approved later one.
            let approved = ranked.iter().map(|index| &routes[*index]).find(|route| {
                if !config.same_provider_account_failover
                    && self.same_provider_failover_target(&route.api_method)
                {
                    return false;
                }
                let selection = crate::provider::RouteSelection::from_model_route(route);
                jcode_provider_core::AutomaticFailoverEligibility {
                    target_pool_approved:
                        crate::provider::MultiProvider::is_failover_route_pool_approved(
                            &selection.routed_model_spec(),
                        ),
                    ..eligibility
                }
                .allowed()
                    && fallback_pool_identity(&route.api_method, &route.provider) != source_identity
            });
            if let Some(route) = approved {
                let target_route =
                    crate::provider::RouteSelection::from_model_route(route).routed_model_spec();
                self.handle_provider_failover_prompt_with_payload(
                    crate::provider::ProviderFailoverPrompt {
                        from_provider: current_provider.clone(),
                        from_label: current_provider,
                        to_provider: route.provider.clone(),
                        to_label: Self::describe_route(route),
                        target_route: Some(target_route),
                        reason: error.to_string(),
                        estimated_input_chars: 0,
                        estimated_input_tokens: 0,
                    },
                    remote_resend,
                );
                return true;
            }
        }
        // No approved automatic target: preserve unrestricted manual choice,
        // still ordered by the shared ranking.
        let Some(&index) = ranked.first() else {
            return false;
        };
        let route = routes[index].clone();
        let target_label = Self::describe_route(&route);
        let from_method = crate::provider::ModelRouteApiMethod::parse(&current_api_method);
        let from_label = if current_api_method.is_empty() {
            current_provider.clone()
        } else {
            format!("{} via {}", current_provider, from_method.display_label())
        };

        let remote_resend = if self.is_remote { remote_resend } else { None };

        self.offer_manual_fallback(
            crate::provider::RouteSelection::from_model_route(&route),
            target_label,
            from_label,
            remote_resend,
        );
        true
    }

    fn offer_manual_fallback(
        &mut self,
        selection: crate::provider::RouteSelection,
        target_label: String,
        from_label: String,
        remote_resend: Option<super::super::FallbackResendPayload>,
    ) {
        // The raw error was already shown by the caller just above this offer,
        // so only name the failed route here instead of echoing the error text
        // a second time.
        let key_label = crate::tui::keybind::fallback_switch_key_label();
        self.push_display_message(DisplayMessage::system(format!(
            "↪ Press {} to switch to {} and resend.",
            key_label, target_label,
        )));
        self.set_status_notice(format!(
            "Press {} to switch to {}",
            key_label, selection.model
        ));
        self.pending_fallback_offer = Some(super::super::PendingFallbackOffer {
            selection,
            target_label,
            from_label,
            remote_resend,
        });
    }
}

impl App {
    pub(in super::super) fn handle_provider_failover_prompt_with_payload(
        &mut self,
        prompt: crate::provider::ProviderFailoverPrompt,
        remote_resend: Option<super::super::FallbackResendPayload>,
    ) {
        // Duplicate provider prompts must not replace the held payload, restart
        // a countdown, or dispatch another switch before acknowledgement.
        if self.pending_provider_failover.is_some()
            || self.pending_automatic_failover_route.is_some()
            || self.pending_automatic_failover_request_id.is_some()
            || self.automatic_failover_stopped
        {
            return;
        }
        // Capture the source while the failed request still owns its
        // selection. Clearing the retry slot below releases that evidence.
        let config = crate::config::Config::load().provider;
        let same_provider_blocked = !config.same_provider_account_failover
            && prompt
                .target_route
                .as_deref()
                .is_some_and(|target| self.same_provider_failover_target(target));
        let exhausted_account = if self.is_serverless_session()
            && jcode_provider_core::is_definitive_usage_exhaustion(&prompt.reason)
        {
            let method = self.fallback_source_method(&self.current_model_for_fallback());
            jcode_provider_core::route_pool_key(&method)
        } else {
            None
        };
        super::super::commands::disable_auto_poke(self);
        self.overnight_auto_poke = None;
        self.clear_pending_remote_retry();
        self.pending_provider_failover = None;
        self.pending_automatic_failover_route = None;
        self.clear_pending_fallback_offer();
        let reason = Self::compact_provider_failure(&prompt.reason);
        // The caller often printed the provider error just above. Do not
        // repeat the same cause on the next line.
        let cause_already_shown = self
            .display_messages
            .last()
            .is_some_and(|message| message.role == "error" && message.content.contains(&reason));
        let manual_message = if cause_already_shown {
            format!("Use /model to switch to {} and resend.", prompt.to_label)
        } else {
            format!(
                "{} unavailable: {}\nUse /model to switch to {} and resend.",
                prompt.from_label, reason, prompt.to_label,
            )
        };

        if remote_resend
            .as_ref()
            .is_some_and(|payload| payload.retry_attempts >= Self::AUTO_RETRY_MAX_ATTEMPTS)
            && config.cross_provider_failover == crate::config::CrossProviderFailoverMode::Countdown
        {
            self.automatic_failover_stopped = true;
            if let Some(payload) = remote_resend {
                self.restore_failover_payload(payload);
            }
            self.push_display_message(DisplayMessage::system(format!(
                "Stopped automatic failover after {} retries. Use /model to choose a working account and resend manually.",
                Self::AUTO_RETRY_MAX_ATTEMPTS
            )));
            self.set_status_notice("Paused: automatic failover retry limit reached");
            return;
        }
        match config.cross_provider_failover {
            crate::config::CrossProviderFailoverMode::Manual => {
                if let Some(payload) = remote_resend {
                    self.restore_failover_payload(payload);
                }
                self.push_display_message(DisplayMessage::system(manual_message));
                self.set_status_notice(format!(
                    "{} unavailable; switch manually if desired",
                    prompt.from_label
                ));
            }
            crate::config::CrossProviderFailoverMode::Countdown
                if !same_provider_blocked
                    && prompt.target_route.as_deref().is_some_and(|route| {
                        self.is_remote
                            || crate::provider::MultiProvider::is_failover_route_pool_approved(
                                route,
                            )
                    })
                    && (!self.is_remote || remote_resend.is_some()) =>
            {
                let Some(target) = prompt.target_route.as_ref() else {
                    return;
                };
                if self
                    .automatic_failover_targets
                    .iter()
                    .any(|attempt| &attempt.target == target)
                    || (self.is_serverless_session()
                        && target
                            .split_once(':')
                            .is_some_and(|(method, _)| self.exhausted_during_turn(method)))
                    || self.automatic_failover_targets.len()
                        >= usize::from(Self::AUTO_RETRY_MAX_ATTEMPTS)
                {
                    self.automatic_failover_stopped = true;
                    if let Some(payload) = remote_resend {
                        self.restore_failover_payload(payload);
                    }
                    self.pending_turn = false;
                    self.push_display_message(DisplayMessage::system(
                        "Stopped automatic failover: no working route found. Use /model to choose an account and resend manually.".to_string(),
                    ));
                    self.set_status_notice("Paused: automatic failover stopped");
                    return;
                }
                // Only the first switch gets the fast path. An exhausted
                // fallback must not create an instantaneous account loop.
                let immediate = config.exhausted_usage_immediate_failover
                    && self.automatic_failover_targets.is_empty();
                self.automatic_failover_targets
                    .push(AutomaticFailoverAttempt {
                        exhausted_account,
                        target: target.clone(),
                    });
                self.pending_provider_failover = Some(super::super::PendingProviderFailover {
                    prompt: prompt.clone(),
                    deadline: Instant::now() + Duration::from_secs(if immediate { 0 } else { 3 }),
                    remote_resend,
                });
                // One line for the cause, one line for the switch. Nothing else.
                // Callers that already printed the provider error skip the cause.
                if !self
                    .display_messages
                    .last()
                    .is_some_and(|message| message.role == "error")
                {
                    self.push_display_message(DisplayMessage::error(format!(
                        "{}: {}",
                        prompt.from_label, reason
                    )));
                }
                if immediate {
                    // Reuse the normal switch path, including target/pool revalidation
                    // and remote route acknowledgement before resending the payload.
                    self.maybe_progress_provider_failover_countdown();
                    if self.pending_automatic_failover_route.is_some() {
                        self.push_display_message(DisplayMessage::system(
                            Self::failover_switching_message(&prompt.to_label),
                        ));
                    }
                    return;
                }
                self.push_display_message(DisplayMessage::system(
                    Self::failover_countdown_message(&prompt.to_label),
                ));
                self.set_status_notice(format!(
                    "Provider auto-switch → {} in 3s (Esc to cancel)",
                    prompt.to_label
                ));
            }
            _ => {
                if let Some(payload) = remote_resend {
                    self.restore_failover_payload(payload);
                }
                self.push_display_message(DisplayMessage::system(manual_message));
                self.set_status_notice(format!(
                    "{} unavailable; manual switch suggested",
                    prompt.from_label
                ));
            }
        }
    }
}

impl App {
    /// Attempt automatic compaction and retry when context limit is exceeded.
    /// Returns true if the retry succeeded.
    pub(in super::super) async fn try_auto_compact_and_retry(
        &mut self,
        terminal: &mut DefaultTerminal,
        event_stream: &mut EventStream,
    ) -> bool {
        if self.is_remote || !self.provider.supports_compaction() {
            return false;
        }

        self.push_display_message(DisplayMessage::system(
            "⚠️ Context limit exceeded - auto-compacting and retrying...".to_string(),
        ));

        // Sync any actually observed stream token count without fabricating
        // `self.context_limit` (an upstream route may enforce a smaller window).
        let compaction = self.registry.compaction();
        let compact_started = match compaction.try_write() {
            Ok(mut manager) => {
                let mut provider_messages = self.materialized_provider_messages();
                if let Some(observed_tokens) = self.current_stream_context_tokens() {
                    manager.update_observed_input_tokens(observed_tokens);
                }
                let usage = manager.context_usage_with(&provider_messages);
                if usage > 1.5 {
                    let recovery = manager.recover_within_budget(&mut provider_messages);
                    if recovery.did_anything() {
                        self.messages = provider_messages;
                        self.sync_session_compaction_state_from_manager(&manager);
                        drop(manager);
                        self.reset_state_for_compaction_retry();

                        self.push_display_message(DisplayMessage::system(format!(
                            "{} Retrying...",
                            recovery.summary_line(usage)
                        )));
                        return self.run_compaction_retry_turn(terminal, event_stream).await;
                    }
                    false
                } else {
                    match manager.force_compact_with(&provider_messages, self.provider.clone()) {
                        Ok(()) => true,
                        Err(_) => match manager.hard_compact_with(&provider_messages) {
                            Ok(_) => {
                                self.sync_session_compaction_state_from_manager(&manager);
                                drop(manager);
                                self.reset_state_for_compaction_retry();

                                self.push_display_message(DisplayMessage::system(
                                    "✓ Context compacted (emergency). Retrying...".to_string(),
                                ));
                                return self
                                    .run_compaction_retry_turn(terminal, event_stream)
                                    .await;
                            }
                            Err(_) => false,
                        },
                    }
                }
            }
            Err(_) => false,
        };

        if !compact_started {
            return false;
        }

        // Wait for compaction to finish (up to 60s), reacting to Bus event
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        self.status = ProcessingStatus::RunningTool("compacting context...".to_string());
        let mut bus_rx = Bus::global().subscribe();

        loop {
            if std::time::Instant::now() >= deadline {
                self.push_display_message(DisplayMessage::error(
                    "Auto-compaction timed out.".to_string(),
                ));
                return false;
            }

            // Redraw UI while we wait
            let _ = terminal.draw(|frame| crate::tui::ui::draw(frame, self));

            let compaction = self.registry.compaction();
            let done = if let Ok(mut manager) = compaction.try_write() {
                let provider_messages = self.materialized_provider_messages();
                if let Some(event) = manager.poll_compaction_event_with(&provider_messages) {
                    self.sync_session_compaction_state_from_manager(&manager);
                    self.handle_compaction_event(event);
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if done {
                break;
            }

            // Wait for Bus notification or timeout (instead of sleep-polling)
            let timeout = tokio::time::sleep(Duration::from_secs(1));
            tokio::select! {
                _ = bus_rx.recv() => {}
                _ = timeout => {}
            }
        }

        self.push_display_message(DisplayMessage::system(
            "✓ Context compacted. Retrying...".to_string(),
        ));

        self.reset_state_for_compaction_retry();

        // Retry the turn
        self.run_compaction_retry_turn(terminal, event_stream).await
    }
}
