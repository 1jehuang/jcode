//! Session-local confirmation state. Credentials and redemption keys never enter the bus.
//!
//! Both OpenAI banked resets and Claude session-limit resets follow the same
//! contract: a read-only check pins one login, the user reviews it, and only an
//! explicit `confirm` spends the reset.
use super::{App, DisplayMessage};
use crate::tui::TuiState;
use crate::usage::{PendingAnthropicLimitReset, PendingOpenAiUsageReset};
use tokio::sync::oneshot;

pub(super) type SubscriptionRoute = (jcode_provider_core::ActiveProvider, String);

const USAGE: &str = "Usage: /reset usage limits <openai|claude> [confirm|cancel]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Provider {
    OpenAi,
    Claude,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Claude => "Claude",
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::OpenAi => "/reset usage limits openai",
            Self::Claude => "/reset usage limits claude",
        }
    }

    fn reset_noun(self) -> &'static str {
        match self {
            Self::OpenAi => "usage reset",
            Self::Claude => "session-limit reset",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    /// `None` means bare `/reset`: pick the provider of the active login.
    Prepare(Option<Provider>),
    Confirm(Provider),
    Cancel(Provider),
    Invalid,
}

fn parse(input: &str) -> Option<Action> {
    let words: Vec<_> = input.split_whitespace().collect();
    if words.first().copied() != Some("/reset") {
        return None;
    }
    let provider = |word: &str| match word.to_ascii_lowercase().as_str() {
        "openai" | "codex" | "chatgpt" => Some(Provider::OpenAi),
        "claude" | "anthropic" => Some(Provider::Claude),
        _ => None,
    };
    Some(match words.as_slice() {
        // The command palette offers /reset itself. It must open the read-only
        // review, not leave the user in a usage/confirm-without-pending loop.
        ["/reset"] => Action::Prepare(None),
        ["/reset", "usage", "limits", name] => match provider(name) {
            Some(provider) => Action::Prepare(Some(provider)),
            None => Action::Invalid,
        },
        ["/reset", "usage", "limits", name, "confirm"] => match provider(name) {
            Some(provider) => Action::Confirm(provider),
            None => Action::Invalid,
        },
        ["/reset", "usage", "limits", name, "cancel"] => match provider(name) {
            Some(provider) => Action::Cancel(provider),
            None => Action::Invalid,
        },
        _ => Action::Invalid,
    })
}

/// A prepared, account-pinned redemption. Holds credentials, so it never
/// leaves this module.
#[derive(Clone, Debug)]
pub(super) enum Pending {
    OpenAi(Box<PendingOpenAiUsageReset>),
    Claude(PendingAnthropicLimitReset),
}

impl Pending {
    fn account_label(&self) -> Option<&str> {
        match self {
            Self::OpenAi(pending) => pending.account_label(),
            Self::Claude(pending) => pending.account_label(),
        }
    }

    fn confirmation_message(&self) -> String {
        match self {
            Self::OpenAi(pending) => pending.confirmation_message(),
            Self::Claude(pending) => claude_confirmation_message(pending),
        }
    }
}

fn claude_confirmation_message(pending: &PendingAnthropicLimitReset) -> String {
    let mut message = format!("Claude account: {}", pending.account_display());
    for line in pending.confirmation_details() {
        message.push('\n');
        message.push_str(&line);
    }
    let command = Provider::Claude.command();
    message.push_str(&format!(
        "\nThis spends this week's session-limit reset and cannot be undone. It does not buy credits or raise your plan limits.\nConfirm: {command} confirm\nCancel: {command} cancel"
    ));
    message
}

#[derive(Debug)]
enum Reply<P> {
    /// `Err(message)` means nothing can be claimed right now. Nothing changed.
    Prepared(anyhow::Result<Result<P, String>>),
    Redeemed(anyhow::Result<String>),
    /// A definitive response, but not permission to clear a quota deadline.
    Unchanged(String),
}

#[derive(Debug)]
pub(super) struct ResetState<P = Pending> {
    pending: Option<P>,
    /// Provider of the pending confirmation or the operation in flight.
    provider: Provider,
    receiver: Option<oneshot::Receiver<Reply<P>>>,
    redeeming: bool,
    cancelled: bool,
    redeem_account: Option<String>,
    /// Exact login for the reset card, including any follow-up daemon refresh.
    pub(super) display_source_key: Option<String>,
    pub(super) refresh_usage: bool,
    /// The hold's reset, daemon causal fence, and the login it waits for.
    pub(super) limit_wait: Option<(
        std::time::Instant,
        crate::protocol::UsageRecoveryCursor,
        SubscriptionRoute,
    )>,
    /// A request rejection outranks a usage endpoint still reporting headroom.
    pub(super) openai_quota_rejected: bool,
    quota_refresh: Option<oneshot::Receiver<()>>,
    // Outer Some means invalidation is needed, inner None means the default account.
    pub(super) invalidate_account: Option<(Provider, Option<String>)>,
    pub(super) invalidate_requests: std::collections::HashMap<u64, Option<std::time::Instant>>,
}

impl<P> Default for ResetState<P> {
    fn default() -> Self {
        Self {
            pending: None,
            provider: Provider::OpenAi,
            receiver: None,
            redeeming: false,
            cancelled: false,
            redeem_account: None,
            display_source_key: None,
            refresh_usage: false,
            limit_wait: None,
            openai_quota_rejected: false,
            quota_refresh: None,
            invalidate_account: None,
            invalidate_requests: Default::default(),
        }
    }
}

impl<P> ResetState<P> {
    pub(super) fn has_pending_confirmation(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn is_running(&self) -> bool {
        self.receiver.is_some() || self.quota_refresh.is_some()
    }

    fn finish(&mut self, reply: Reply<P>) -> String {
        self.receiver = None;
        self.redeeming = false;
        let name = self.provider.name();
        let noun = self.provider.reset_noun();
        match reply {
            Reply::Prepared(Ok(result)) => {
                if self.cancelled {
                    return format!("{name} {noun} preparation cancelled.");
                }
                match result {
                    Ok(pending) => {
                        self.pending = Some(pending);
                        format!("{name} {noun} is ready for review.")
                    }
                    Err(message) => {
                        self.pending = None;
                        format!("{message} No limits were changed.")
                    }
                }
            }
            Reply::Prepared(Err(error)) => format!("Could not prepare {name} {noun}: {error}"),
            Reply::Redeemed(Ok(message)) | Reply::Unchanged(message) => {
                self.pending = None;
                message
            }
            Reply::Redeemed(Err(error)) => format!(
                "{name} reset result is uncertain: {error}\n{}",
                if self.pending.is_some() {
                    format!(
                        "The same reset is still pending. Retry {} confirm to reuse the same request, or cancel explicitly.",
                        self.provider.command()
                    )
                } else {
                    "The pending reset was cancelled. Check /usage before preparing another reset."
                        .to_string()
                }
            ),
        }
    }
}

fn is_hard_openai_quota_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "usage_limit_reached",
        "insufficient_quota",
        "usage limit has been reached",
        "usage limit reached",
        "you have hit your usage limit",
        "you've hit your usage limit",
        "you’ve hit your usage limit",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

async fn prepare(provider: Provider) -> anyhow::Result<Result<Pending, String>> {
    match provider {
        Provider::OpenAi => Ok(crate::usage::prepare_openai_usage_reset()
            .await?
            .map(|pending| Pending::OpenAi(Box::new(pending)))
            .ok_or_else(|| "No banked OpenAI usage resets are available.".to_string())),
        Provider::Claude => Ok(crate::usage::prepare_anthropic_limit_reset(
            crate::auth::claude::active_account_label(),
        )
        .await?
        .map(Pending::Claude)
        .map_err(|unavailable| unavailable.message())),
    }
}

async fn redeem(pending: &Pending) -> Reply<Pending> {
    Reply::Redeemed(match pending {
        Pending::OpenAi(pending) => match crate::usage::consume_openai_usage_reset(pending).await {
            Ok(outcome) if !outcome.redeemed_now() => return Reply::Unchanged(outcome.message()),
            result => result.map(|outcome| outcome.message()),
        },
        Pending::Claude(pending) => {
            match crate::usage::consume_anthropic_limit_reset(pending).await {
                Ok(outcome) if !outcome.limits_cleared() => {
                    return Reply::Unchanged(outcome.message());
                }
                result => result.map(|outcome| outcome.message()),
            }
        }
    })
}

impl App {
    /// The OAuth subscription login whose usage limit a held turn can wait out.
    pub(super) fn subscription_usage_route(&self) -> Option<SubscriptionRoute> {
        use jcode_provider_core::ActiveProvider;
        if self.remote_resolved_credential != Some(jcode_provider_core::ResolvedCredential::Oauth) {
            return None;
        }
        let provider = self
            .remote_provider_name
            .as_deref()
            .and_then(jcode_provider_core::parse_provider_hint)
            .filter(|p| matches!(p, ActiveProvider::OpenAI | ActiveProvider::Claude))?;
        Some((provider, self.remote_provider_oauth_account_label.clone()?))
    }

    /// Applies a daemon usage report and releases any hold its recoveries satisfy.
    pub(super) fn apply_account_usage(&mut self, usage: crate::protocol::ServerEvent) -> bool {
        if let crate::protocol::ServerEvent::AccountUsage {
            anthropic,
            openai,
            recoveries,
            ..
        } = usage
        {
            if self.is_remote && !self.is_replay {
                crate::tui::ui::header::startup_limits::remember(&anthropic, &openai);
            }
            crate::usage::set_remote_account_usage(anthropic, openai);
            for recovery in &recoveries {
                self.resume_after_usage_recovery(recovery);
            }
            crate::tui::ui::prepare::invalidate_header_prep_cache();
        }
        true
    }

    /// Splits a definitive usage exhaustion: a subscription login's is held
    /// until its reset (returned route), any other is final (`true`).
    pub(super) fn classify_usage_exhaustion(
        &self,
        message: &str,
    ) -> (bool, Option<SubscriptionRoute>) {
        if !jcode_provider_core::is_definitive_usage_exhaustion(message) {
            return (false, None);
        }
        let route = self.subscription_usage_route();
        (route.is_none(), route)
    }

    /// Watch for an early reset of the login the new hold is waiting for.
    pub(super) fn watch_usage_recovery(
        &mut self,
        route: Option<SubscriptionRoute>,
        cursor: Option<crate::protocol::UsageRecoveryCursor>,
    ) {
        self.usage_reset.limit_wait = self
            .rate_limit_reset
            .zip(cursor)
            .zip(route)
            .map(|((reset, cursor), route)| (reset, cursor, route));
    }

    pub(super) fn resume_after_usage_recovery(
        &mut self,
        recovery: &crate::protocol::AccountUsageRecovery,
    ) -> bool {
        let Some((reset, since, held)) = &self.usage_reset.limit_wait else {
            return false;
        };
        let Some(cursor) = &recovery.cursor else {
            return false;
        };
        // Only the held login's recovery counts, and only while it is still selected.
        if self.rate_limit_reset != Some(*reset)
            || cursor.daemon != since.daemon
            || cursor.sequence <= since.sequence
            || jcode_provider_core::parse_provider_hint(&recovery.provider) != Some(held.0)
            || recovery.account_label != held.1
            || self.subscription_usage_route().as_ref() != Some(held)
            || self.is_processing
            || self.rate_limit_pending_message.is_none()
            || matches!(
                self.status,
                super::ProcessingStatus::WaitingForNetwork { .. }
            )
        {
            return false;
        }
        let now = std::time::Instant::now();
        if let Some(pending) = self.rate_limit_pending_message.as_mut() {
            pending.retry_at = Some(now);
        }
        self.rate_limit_reset = Some(now);
        self.usage_reset.limit_wait = None;
        self.usage_reset.openai_quota_rejected = false;
        self.set_status_notice("Usage available; resuming");
        true
    }

    pub(super) fn refresh_openai_usage_after_quota_error(&mut self, error: &str) {
        if !is_hard_openai_quota_error(error)
            || self.info_widget_data().auth_method
                != crate::tui::info_widget::AuthMethod::OpenAIOAuth
        {
            return;
        }
        self.usage_reset.openai_quota_rejected = true;
        if crate::tui::is_ssh_remote() || self.usage_reset.quota_refresh.is_some() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let email = self.openai_widget_account_email();
        let (sender, receiver) = oneshot::channel();
        self.usage_reset.quota_refresh = Some(receiver);
        runtime.spawn(async move {
            // Refresh only a uniquely identified session account. The global
            // active login may belong to an entirely different session.
            if let Some(email) = email {
                let accounts = crate::auth::codex::list_accounts().unwrap_or_default();
                let mut matches = accounts.iter().filter(|account| {
                    account.email.as_deref().is_some_and(|candidate| {
                        candidate.trim().eq_ignore_ascii_case(email.trim())
                    })
                });
                if let Some(account) = matches.next()
                    && matches.next().is_none()
                {
                    // Quota snapshots only, never provider cooldowns.
                    crate::usage::invalidate_openai_usage_cache(Some(&account.label)).await;
                }
            }
            let _ = sender.send(());
        });
    }

    /// Bare `/reset` targets the provider of the active login. Claude logins
    /// get the session-limit reset, everything else keeps the OpenAI default.
    fn default_reset_provider(&self) -> Provider {
        match self.info_widget_data().auth_method {
            crate::tui::info_widget::AuthMethod::AnthropicOAuth => Provider::Claude,
            _ => Provider::OpenAi,
        }
    }

    pub(super) fn handle_usage_reset_command(&mut self, input: &str) -> bool {
        let Some(action) = parse(input) else {
            return false;
        };
        let action = match action {
            Action::Prepare(None) => {
                // A pending review or in-flight check stays the target of a bare /reset.
                let provider =
                    if self.usage_reset.pending.is_some() || self.usage_reset.receiver.is_some() {
                        self.usage_reset.provider
                    } else {
                        self.default_reset_provider()
                    };
                Action::Prepare(Some(provider))
            }
            action => action,
        };
        let current = self.usage_reset.provider;
        let busy = self.usage_reset.receiver.is_some();
        let has_pending = self.usage_reset.pending.is_some();
        let message = match action {
            // Bare /reset is resolved to a provider above.
            Action::Invalid | Action::Prepare(None) => USAGE.to_string(),
            Action::Cancel(provider) if self.usage_reset.redeeming => format!(
                "The confirmed {} reset is already in flight and cannot be cancelled. Wait for its result before cancelling the pending confirmation.",
                if provider == current {
                    provider.name()
                } else {
                    current.name()
                }
            ),
            Action::Cancel(provider) if (has_pending || busy) && provider != current => format!(
                "No {} reset is pending. The pending {} reset is unchanged.",
                provider.name(),
                current.name()
            ),
            Action::Cancel(provider) => {
                self.usage_reset.pending = None;
                self.usage_reset.cancelled = true;
                format!(
                    "{} {} confirmation cleared. This does not undo any reset already requested. Check /usage before preparing another reset.",
                    provider.name(),
                    provider.reset_noun()
                )
            }
            Action::Prepare(Some(provider)) if has_pending && provider == current => self
                .usage_reset
                .pending
                .as_ref()
                .unwrap()
                .confirmation_message(),
            _ if busy => format!(
                "A {} reset operation is already in flight. Please wait.",
                current.name()
            ),
            Action::Prepare(Some(provider)) if has_pending => format!(
                "A {} reset is still pending review. Run {} cancel before checking {} resets.",
                current.name(),
                current.command(),
                provider.name()
            ),
            Action::Confirm(provider) if !has_pending || provider != current => format!(
                "No {} reset is pending. First run {} and review the confirmation.",
                provider.name(),
                provider.command()
            ),
            Action::Prepare(Some(provider)) | Action::Confirm(provider) => {
                let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                    self.push_display_message(DisplayMessage::error(format!(
                        "{} {} requires an active async runtime.",
                        provider.name(),
                        provider.reset_noun()
                    )));
                    return true;
                };
                let (sender, receiver) = oneshot::channel();
                self.usage_reset.provider = provider;
                self.usage_reset.receiver = Some(receiver);
                self.usage_reset.cancelled = false;
                let pending = self.usage_reset.pending.clone();
                let redeeming = matches!(action, Action::Confirm(_));
                self.usage_reset.redeeming = redeeming;
                self.usage_reset.redeem_account = pending
                    .as_ref()
                    .and_then(|pending| pending.account_label().map(str::to_owned));
                runtime.spawn(async move {
                    let reply = if let Some(pending) = pending {
                        redeem(&pending).await
                    } else {
                        Reply::Prepared(prepare(provider).await)
                    };
                    let _ = sender.send(reply);
                });
                match (redeeming, provider) {
                    (true, provider) => {
                        format!("Requesting the confirmed {} reset...", provider.name())
                    }
                    (false, Provider::OpenAi) => {
                        "Checking available banked OpenAI usage resets (read-only)...".into()
                    }
                    (false, Provider::Claude) => {
                        "Checking the Claude session-limit reset for this login (read-only)..."
                            .into()
                    }
                }
            }
        };
        self.push_display_message(DisplayMessage::system(message));
        true
    }

    pub(super) fn poll_usage_reset(&mut self) -> bool {
        if self
            .usage_reset
            .limit_wait
            .as_ref()
            .is_some_and(|(reset, ..)| self.rate_limit_reset != Some(*reset))
        {
            self.usage_reset.limit_wait = None;
        }
        if let Some(receiver) = self.usage_reset.quota_refresh.as_mut()
            && !matches!(
                receiver.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            )
        {
            // Only the cached snapshot is refreshed. Never pop an unrequested
            // usage card into the transcript after a quota error.
            self.usage_reset.quota_refresh = None;
        }
        // A report already in flight may have read pre-reset state. Queue a fresh
        // report after it completes instead of silently dropping the refresh.
        if self.usage_reset.refresh_usage && !self.usage_report_refreshing {
            self.usage_reset.refresh_usage = false;
            self.request_usage_report();
        }
        let Some(receiver) = self.usage_reset.receiver.as_mut() else {
            return false;
        };
        let reply = match receiver.try_recv() {
            Ok(reply) => reply,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => {
                let error = anyhow::anyhow!("The reset worker stopped before returning a result");
                if self.usage_reset.redeeming {
                    Reply::Redeemed(Err(error))
                } else {
                    Reply::Prepared(Err(error))
                }
            }
        };
        let attempted = matches!(reply, Reply::Redeemed(_) | Reply::Unchanged(_));
        if attempted {
            // Use the login pinned at confirmation, not a masked name or the
            // currently active account, which may have changed by now.
            let account = self.usage_reset.redeem_account.take();
            let provider = match self.usage_reset.provider {
                Provider::OpenAi => "openai",
                Provider::Claude => "claude",
            };
            let label = account.as_deref().unwrap_or("default");
            self.usage_reset.display_source_key = Some(format!("{provider}:oauth:{label}"));
            if self.is_remote && matches!(reply, Reply::Redeemed(Ok(_))) {
                self.usage_reset.invalidate_account = Some((self.usage_reset.provider, account));
            }
        }
        let message = self.usage_reset.finish(reply);
        let message = if !attempted {
            self.usage_reset
                .pending
                .as_ref()
                .map(|pending| pending.confirmation_message())
                .unwrap_or(message)
        } else {
            message
        };
        self.push_display_message(DisplayMessage::system(message));
        if attempted {
            crate::tui::ui::prepare::invalidate_header_prep_cache();
            self.push_usage_loading_card();
            self.usage_reset.refresh_usage = true;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_recovery_resumes_only_fresh_matching_subscription_holds() {
        use crate::protocol::{AccountUsageRecovery, ServerEvent};
        use std::time::{Duration, Instant};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        for provider in ["openai", "claude"] {
            let mut app = crate::tui::app::tests::create_test_app();
            app.is_remote = true;
            app.remote_provider_name = Some(provider.into());
            app.remote_provider_oauth_account_label = Some("held-account".into());
            app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
            app.is_processing = true;
            app.current_message_id = Some(12);
            app.input = "keep my draft".into();
            app.rate_limit_pending_message = Some(super::super::PendingRemoteMessage {
                jarvis_voice: false,
                content: "finish my task".into(),
                images: vec![],
                is_system: false,
                system_reminder: None,
                auto_retry: false,
                retry_attempts: 0,
                retry_at: None,
            });
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let identity = crate::protocol::TurnIdentity {
                runtime_generation: "test-turn".into(),
                turn_id: 1,
            };
            app.handle_server_event(
                ServerEvent::TurnStarted {
                    identity: identity.clone(),
                },
                &mut remote,
            );
            app.handle_server_event(
                ServerEvent::TurnEvent {
                    identity,
                    usage_recovery: Some(crate::protocol::UsageRecoveryCursor {
                        daemon: "test-daemon".into(),
                        sequence: 10,
                    }),
                    event: Box::new(ServerEvent::Error {
                        id: 12,
                        message: "usage_limit_reached; resets in 1h".into(),
                        retry_after_secs: Some(3600),
                    }),
                },
                &mut remote,
            );
            let reset = app.rate_limit_reset.expect("subscription quota stays held");
            assert!(reset > Instant::now() + Duration::from_secs(3500));
            let since = app
                .usage_reset
                .limit_wait
                .as_ref()
                .expect("watch for early resets")
                .1
                .sequence;
            let event = |label: &str, at| ServerEvent::AccountUsage {
                id: 0,
                anthropic: vec![],
                openai: vec![],
                recoveries: vec![AccountUsageRecovery {
                    provider: provider.into(),
                    account_label: label.into(),
                    checked_at_unix_ms: i64::MIN,
                    cursor: Some(crate::protocol::UsageRecoveryCursor {
                        daemon: "test-daemon".into(),
                        sequence: at,
                    }),
                }],
            };
            app.handle_server_event(event("other-account", since + 1), &mut remote);
            // Switching logins keeps the hold but must not let the new login release it.
            app.remote_provider_oauth_account_label = Some("other-account".into());
            app.handle_server_event(event("other-account", since + 1), &mut remote);
            app.handle_server_event(event("held-account", since + 1), &mut remote);
            assert_eq!(app.rate_limit_reset, Some(reset));
            app.remote_provider_oauth_account_label = Some("held-account".into());
            let legacy = serde_json::from_value(serde_json::json!({
                "type": "account_usage", "id": 0, "anthropic": [], "openai": [],
                "recoveries": [{ "provider": provider, "account_label": "held-account", "checked_at_unix_ms": i64::MAX }]
            })).unwrap();
            app.handle_server_event(legacy, &mut remote);
            let mut restarted = event("held-account", u64::MAX);
            if let ServerEvent::AccountUsage { recoveries, .. } = &mut restarted {
                recoveries[0].cursor.as_mut().unwrap().daemon = "another-daemon".into();
            }
            app.handle_server_event(restarted, &mut remote);
            assert_eq!(app.rate_limit_reset, Some(reset));
            app.handle_server_event(event("held-account", since), &mut remote);
            assert_eq!(app.rate_limit_reset, Some(reset));
            app.handle_server_event(event("held-account", since + 1), &mut remote);
            assert!(app.rate_limit_reset.unwrap() <= Instant::now());
            let pending = app.rate_limit_pending_message.as_ref().unwrap();
            assert!(pending.retry_at.unwrap() <= Instant::now());
            assert_eq!(
                pending.retry_attempts, 1,
                "usage probes do not spend retries"
            );
            assert_eq!(pending.content, "finish my task");
            assert_eq!(app.input, "keep my draft");
            app.clear_pending_remote_retry();
            app.handle_server_event(event("held-account", since + 2), &mut remote);
            assert!(
                app.rate_limit_reset.is_none(),
                "late probes cannot revive a cancelled turn"
            );
        }
    }

    #[test]
    fn usage_reset_parser_claims_malformed_commands() {
        for input in [
            "/reset usage",
            "/reset usage limits gemini",
            "/reset usage limits openai confirm extra",
            "/reset usage limits claude now",
        ] {
            assert_eq!(parse(input), Some(Action::Invalid));
        }
        assert_eq!(parse("/reset"), Some(Action::Prepare(None)));
        assert_eq!(
            parse("/reset usage limits openai"),
            Some(Action::Prepare(Some(Provider::OpenAi)))
        );
        assert_eq!(
            parse("/reset usage limits openai confirm"),
            Some(Action::Confirm(Provider::OpenAi))
        );
        assert_eq!(
            parse("/reset usage limits openai cancel"),
            Some(Action::Cancel(Provider::OpenAi))
        );
        assert_eq!(
            parse("/reset usage limits claude"),
            Some(Action::Prepare(Some(Provider::Claude)))
        );
        assert_eq!(
            parse("/reset usage limits Anthropic confirm"),
            Some(Action::Confirm(Provider::Claude))
        );
        assert_eq!(
            parse("/reset usage limits claude cancel"),
            Some(Action::Cancel(Provider::Claude))
        );
        assert_eq!(parse("/resetting"), None);
    }

    #[test]
    fn claude_confirm_requires_a_claude_review_not_an_openai_one() {
        let mut app = crate::tui::app::tests::create_test_app();
        assert!(app.handle_usage_reset_command("/reset usage limits claude confirm"));
        assert!(app.usage_reset.receiver.is_none());
        let last = &app.display_messages.last().unwrap().content;
        assert!(last.contains("No Claude reset is pending"), "{last}");
        assert!(last.contains("/reset usage limits claude"), "{last}");
    }

    #[test]
    fn unavailable_claude_reset_is_reported_without_pending_state() {
        let mut state = ResetState::<String> {
            provider: Provider::Claude,
            ..Default::default()
        };
        let message = state.finish(Reply::Prepared(Ok(Err(
            "A session-limit reset isn't available right now.".into(),
        ))));
        assert!(state.pending.is_none());
        assert!(message.contains("isn't available"));
        assert!(message.contains("No limits were changed"));
    }

    #[test]
    fn claude_uncertain_result_points_at_the_claude_retry_command() {
        let mut state = ResetState::<String> {
            provider: Provider::Claude,
            pending: Some("pinned".into()),
            ..Default::default()
        };
        let message = state.finish(Reply::Redeemed(Err(anyhow::anyhow!("timeout"))));
        assert_eq!(state.pending.as_deref(), Some("pinned"));
        assert!(
            message.contains("/reset usage limits claude confirm"),
            "{message}"
        );
    }

    #[test]
    fn usage_reset_uncertain_result_preserves_exact_pending_request() {
        let mut state = ResetState::<String> {
            pending: Some("same-account-credit-and-uuid".into()),
            ..Default::default()
        };
        state.finish(Reply::Redeemed(Err(anyhow::anyhow!("timeout"))));
        assert_eq!(
            state.pending.as_deref(),
            Some("same-account-credit-and-uuid")
        );
        state.finish(Reply::Unchanged("already redeemed".into()));
        assert!(state.pending.is_none());
    }

    #[test]
    fn usage_reset_cancelled_prepare_cannot_restore_pending() {
        let mut state = ResetState::<String> {
            cancelled: true,
            ..Default::default()
        };
        state.finish(Reply::Prepared(Ok(Ok("discarded".into()))));
        assert!(state.pending.is_none());
        assert!(state.receiver.is_none());
    }

    #[test]
    fn usage_reset_confirm_requires_pending_and_malformed_never_dispatches() {
        let mut app = crate::tui::app::tests::create_test_app();
        assert!(app.handle_usage_reset_command("/reset usage limits openai confirm"));
        assert!(app.usage_reset.receiver.is_none());
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("No OpenAI reset is pending")
        );
        assert!(super::super::commands_dispatch::dispatch_local_command(
            &mut app,
            "/reset usage typo"
        ));
        assert!(app.display_messages.last().unwrap().content.contains(USAGE));
        assert!(!app.is_processing);
    }

    #[test]
    fn usage_reset_in_flight_cancel_keeps_single_worker_and_preserves_input() {
        let mut app = crate::tui::app::tests::create_test_app();
        let (sender, receiver) = oneshot::channel();
        app.usage_reset.receiver = Some(receiver);
        assert!(app.handle_usage_reset_command("/reset usage limits openai confirm"));
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("already in flight")
        );
        assert!(app.handle_usage_reset_command("/reset usage limits openai cancel"));
        assert!(app.handle_usage_reset_command("/reset usage limits openai"));
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("already in flight")
        );
        app.input = "unfinished user draft".into();
        sender
            .send(Reply::Prepared(Ok(Err("none".into()))))
            .unwrap();
        assert!(app.poll_usage_reset());
        assert_eq!(app.input, "unfinished user draft");
        assert!(app.usage_reset.pending.is_none());
        assert!(app.usage_reset.receiver.is_none());
    }

    #[test]
    fn usage_reset_refresh_ack_does_not_complete_active_turn() {
        let mut app = crate::tui::app::tests::create_test_app();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.usage_reset
            .invalidate_requests
            .insert(42, Some(std::time::Instant::now()));
        app.usage_reset.invalidate_requests.insert(43, None);
        app.is_processing = true;
        app.usage_report_refreshing = true;
        app.current_message_id = Some(7);
        assert!(
            app.handle_server_event(crate::protocol::ServerEvent::Done { id: 42 }, &mut remote)
        );
        assert!(app.is_processing);
        assert_eq!(app.current_message_id, Some(7));
        assert!(app.usage_reset.invalidate_requests.contains_key(&43));
        assert!(app.handle_server_event(
            crate::protocol::ServerEvent::Error {
                id: 43,
                message: "cache refresh rejected".into(),
                retry_after_secs: None,
            },
            &mut remote
        ));
        assert!(app.is_processing);
        assert_eq!(app.current_message_id, Some(7));
        assert!(app.usage_reset.invalidate_requests.is_empty());
    }

    #[test]
    fn usage_reset_registered_with_subcommand_completions() {
        let app = crate::tui::app::tests::create_test_app();
        assert!(App::command_accepts_args("/reset"));
        let suggestions = app.get_suggestions_for("/reset usage limits openai ");
        assert!(
            suggestions
                .iter()
                .any(|(command, _)| command.ends_with(" confirm"))
        );
        assert!(
            suggestions
                .iter()
                .any(|(command, _)| command.ends_with(" cancel"))
        );
    }

    #[test]
    fn usage_reset_palette_command_opens_read_only_review() {
        let mut app = crate::tui::app::tests::create_test_app();
        app.input = "/rese".into();
        assert!(app.accept_selected_command_suggestion());
        assert_eq!(app.input, "/reset");
        assert!(!app.accept_selected_command_suggestion());
        assert_eq!(parse(&app.input), Some(Action::Prepare(None)));
        // Without a runtime this exercises dispatch without any network I/O.
        assert!(super::super::commands_dispatch::dispatch_local_command(
            &mut app, "/reset"
        ));
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("active async runtime")
        );
        assert!(app.usage_reset.receiver.is_none());
        assert!(!app.usage_reset.redeeming);
    }

    #[test]
    fn usage_reset_enter_preserves_review_with_trailing_whitespace() {
        let mut app = crate::tui::app::tests::create_test_app();
        for input in ["/reset usage limits openai", "/reset usage limits openai "] {
            app.input = input.into();
            assert!(!app.accept_selected_command_suggestion());
            assert_eq!(
                parse(&app.input),
                Some(Action::Prepare(Some(Provider::OpenAi)))
            );
        }
    }

    #[test]
    fn usage_reset_quota_refresh_excludes_transient_rate_limits() {
        assert!(is_hard_openai_quota_error("usage_limit_reached"));
        assert!(is_hard_openai_quota_error("INSUFFICIENT_QUOTA"));
        assert!(is_hard_openai_quota_error(
            "Rate limited: The usage limit has been reached. Plan: team. Resets in 30d 4h 29m (2026-08-21 04:31 UTC)."
        ));
        assert!(is_hard_openai_quota_error("You’ve hit your usage limit"));
        assert!(!is_hard_openai_quota_error(
            "Rate limited: Too many requests. Resets in 1m."
        ));
        assert!(!is_hard_openai_quota_error("429 too many requests"));
        assert!(!is_hard_openai_quota_error("tokens per minute rate limit"));
        assert!(!is_hard_openai_quota_error("TPM quota exceeded"));
    }

    fn openai_oauth_app() -> App {
        let mut app = crate::tui::app::tests::create_test_app();
        app.is_remote = true;
        app.remote_provider_name = Some("OpenAI".into());
        app.remote_provider_model = Some("gpt-5.4".into());
        app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
        app
    }

    fn finish_openai_reset(app: &mut App, account: Option<&str>) {
        let (sender, receiver) = oneshot::channel();
        app.usage_reset.receiver = Some(receiver);
        app.usage_reset.redeeming = true;
        app.usage_reset.redeem_account = account.map(str::to_owned);
        sender
            .send(Reply::Redeemed(Ok("Reset complete".into())))
            .unwrap();
        assert!(app.poll_usage_reset());
    }

    #[test]
    fn failed_usage_reset_refreshes_display_without_clearing_daemon_quota() {
        for provider in [Provider::Claude, Provider::OpenAi] {
            for reply in [
                Reply::Unchanged("Already used".into()),
                Reply::Redeemed(Err(anyhow::anyhow!("timeout"))),
            ] {
                let mut app = openai_oauth_app();
                let (sender, receiver) = oneshot::channel();
                app.usage_reset.provider = provider;
                app.usage_reset.receiver = Some(receiver);
                app.usage_reset.redeeming = true;
                app.usage_reset.redeem_account = Some("work".into());
                sender.send(reply).unwrap();
                assert!(app.poll_usage_reset());
                assert!(app.usage_reset.refresh_usage);
                assert!(app.usage_reset.invalidate_account.is_none());
            }
        }
    }

    fn report(name: &str, key: Option<&str>) -> crate::usage::ProviderUsage {
        crate::usage::ProviderUsage {
            provider_name: name.into(),
            oauth_source_key: key.map(str::to_owned),
            ..Default::default()
        }
    }

    fn usage_titles(app: &App) -> Vec<&str> {
        app.display_messages
            .iter()
            .filter(|m| m.role == "usage")
            .filter_map(|m| m.title.as_deref())
            .collect()
    }

    #[test]
    fn usage_reset_shows_only_the_pinned_login_until_manual_usage() {
        use super::super::commands::handle_usage_command;

        let mut app = openai_oauth_app();
        finish_openai_reset(&mut app, Some("work"));
        assert_eq!(
            app.usage_reset.invalidate_account,
            Some((Provider::OpenAi, Some("work".into())))
        );

        let mut reports = vec![
            report("OpenAI API key", None),
            report("OpenAI - a***z@example.com ✦", Some("openai:oauth:work-2")),
            report("Cursor", None),
            report("Anthropic (Claude)", Some("claude:oauth:work")),
        ];
        app.handle_usage_report_progress(crate::usage::ProviderUsageProgress {
            results: reports.clone(),
            from_cache: true,
            ..Default::default()
        });
        assert_eq!(usage_titles(&app), ["Usage"]);
        let loading = app.display_messages.last().unwrap();
        assert!(loading.content.starts_with("*busy"));
        assert_eq!(app.status_notice.as_ref().unwrap().0, "Usage → refreshing");

        let name = "OpenAI - a***z@example.com";
        reports.push(report(name, Some("openai:oauth:work")));
        app.handle_usage_report_progress(crate::usage::ProviderUsageProgress {
            results: reports.clone(),
            ..Default::default()
        });
        assert_eq!(usage_titles(&app), [name]);
        app.handle_usage_report(reports.clone());
        assert_eq!(usage_titles(&app), [name]);

        // Supply reports ourselves rather than launching live probes.
        app.usage_report_refreshing = true;
        assert!(handle_usage_command(&mut app, "/usage cursor"));
        app.handle_usage_report(reports.clone());
        assert_eq!(usage_titles(&app), ["Cursor"]);
        app.usage_report_refreshing = true;
        assert!(handle_usage_command(&mut app, "/usage"));
        app.handle_usage_report(reports.clone());
        assert_eq!(usage_titles(&app).len(), reports.len());
    }

    #[test]
    fn usage_reset_default_login_never_falls_back_to_another_account() {
        let mut app = crate::tui::app::tests::create_test_app();
        app.usage_provider_filter = Some("cursor".into());
        finish_openai_reset(&mut app, None);
        let other = report("OpenAI - other", Some("openai:oauth:other"));
        app.handle_usage_report(vec![other.clone(), report("OpenAI API key", None)]);
        assert_eq!(usage_titles(&app), ["Usage"]);
        let missing = app.display_messages.last().unwrap();
        assert!(missing.content.starts_with("*none"));
        assert_eq!(app.status_notice.as_ref().unwrap().0, "Usage → unavailable");

        let name = "OpenAI (ChatGPT)";
        app.handle_usage_report(vec![other, report(name, Some("openai:oauth:default"))]);
        assert_eq!(usage_titles(&app), [name]);
        assert_eq!(app.status_notice.as_ref().unwrap().0, "Usage → updated");
    }

    #[test]
    fn usage_reset_late_report_does_not_restore_a_cleared_card() {
        let mut app = openai_oauth_app();
        finish_openai_reset(&mut app, Some("work"));
        app.clear_display_messages();
        app.handle_usage_report(vec![report("OpenAI - work", Some("openai:oauth:work"))]);
        assert!(usage_titles(&app).is_empty());
    }

    #[test]
    fn quota_rejection_overrides_widget_even_without_runtime_or_usage_snapshot() {
        let mut app = openai_oauth_app();
        app.refresh_openai_usage_after_quota_error("usage_limit_reached");
        assert!(app.usage_reset.openai_quota_rejected);
        let data = app.info_widget_data();
        let usage = data.usage_info.as_ref().unwrap();
        assert!(usage.limit_reached);
        assert!(data.has_data_for(crate::tui::info_widget::WidgetKind::UsageLimits));
        assert!(app.usage_reset.quota_refresh.is_none());
    }

    #[test]
    fn transient_rate_limit_and_api_key_quota_do_not_block_subscription_widget() {
        let mut app = openai_oauth_app();
        app.refresh_openai_usage_after_quota_error("429 too many requests");
        assert!(!app.usage_reset.openai_quota_rejected);
        app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::ApiKey);
        app.refresh_openai_usage_after_quota_error("insufficient_quota");
        assert!(!app.usage_reset.openai_quota_rejected);
        assert!(!app.info_widget_data().usage_info.unwrap().limit_reached);
    }

    #[test]
    fn successful_answer_clears_observed_quota_rejection() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut app = openai_oauth_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.refresh_openai_usage_after_quota_error("usage_limit_reached");
        app.append_streaming_text("Synthetic status text");
        assert!(app.usage_reset.openai_quota_rejected);
        app.handle_server_event(
            crate::protocol::ServerEvent::TextDelta {
                text: "Request now succeeds".into(),
            },
            &mut remote,
        );
        assert!(!app.usage_reset.openai_quota_rejected);
        assert!(!app.info_widget_data().usage_info.unwrap().limit_reached);
    }

    #[test]
    fn remote_widget_without_selected_identity_does_not_borrow_global_quota() {
        let app = openai_oauth_app();
        assert!(app.openai_widget_account_email().is_none());
        let usage = app.info_widget_data().usage_info.unwrap();
        assert!(!usage.available);
        assert!(usage.primary_limit_label.is_none());
        assert!(usage.secondary_limit_label.is_none());
    }

    #[test]
    fn quota_rejection_survives_route_replay_and_failed_switch_but_not_new_route() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _guard = runtime.enter();
        let mut app = openai_oauth_app();
        let mut remote = crate::tui::backend::RemoteConnection::dummy();
        app.refresh_openai_usage_after_quota_error("usage_limit_reached");
        for (model, error, rejected) in [
            ("gpt-5.4", None, true),
            ("gpt-5.5", Some("switch failed"), true),
            ("gpt-5.5", None, false),
        ] {
            app.handle_server_event(
                crate::protocol::ServerEvent::ModelChanged {
                    id: 0,
                    model: model.into(),
                    provider_name: Some("OpenAI".into()),
                    error: error.map(str::to_string),
                    provider_oauth_email: None,
                    provider_oauth_account_label: None,
                    resolved_credential: Some(jcode_provider_core::ResolvedCredential::Oauth),
                    reasoning_effort: None,
                    context_window: None,
                },
                &mut remote,
            );
            assert_eq!(app.usage_reset.openai_quota_rejected, rejected);
        }
    }

    #[test]
    fn redeemed_claude_reset_invalidates_daemon_claude_state_for_pinned_account() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut app = crate::tui::app::tests::create_test_app();
        app.is_remote = true;
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let mut remote = crate::tui::backend::RemoteConnection::dummy();
            let peer = remote.take_dummy_peer().unwrap();
            let (reader, _writer) = peer.into_split();
            let mut reader = BufReader::new(reader);

            // Simulate a confirmed Claude claim pinned to a stored login.
            let (sender, receiver) = oneshot::channel();
            app.usage_reset.provider = Provider::Claude;
            app.usage_reset.receiver = Some(receiver);
            app.usage_reset.redeeming = true;
            app.usage_reset.redeem_account = Some("work".into());
            sender
                .send(Reply::Redeemed(Ok("Claude session limit reset.".into())))
                .unwrap();

            crate::tui::app::remote::handle_tick(&mut app, &mut remote).await;
            assert!(app.usage_reset.invalidate_account.is_none());
            let mut line = String::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                reader.read_line(&mut line),
            )
            .await
            .expect("invalidation request sent")
            .unwrap();
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(value["type"], "invalidate_anthropic_usage", "{line}");
            assert_eq!(value["account_label"], "work");
            let id = value["id"].as_u64().unwrap();
            assert!(app.usage_reset.invalidate_requests.contains_key(&id));

            // The daemon acknowledgement refreshes usage and never ends a turn.
            app.is_processing = true;
            assert!(
                app.handle_server_event(crate::protocol::ServerEvent::Done { id }, &mut remote)
            );
            assert!(app.is_processing);
            assert!(app.usage_reset.invalidate_requests.is_empty());
            assert!(app.usage_reset.refresh_usage);
            app.handle_usage_report(vec![
                report("OpenAI", Some("openai:oauth:work")),
                report("Claude", Some("claude:oauth:work")),
            ]);
            assert_eq!(usage_titles(&app), ["Claude"]);
        });
    }

    #[test]
    fn usage_reset_cannot_cancel_already_submitted_redemption() {
        let mut app = crate::tui::app::tests::create_test_app();
        let (_sender, receiver) = oneshot::channel();
        app.usage_reset.receiver = Some(receiver);
        app.usage_reset.redeeming = true;
        app.handle_usage_reset_command("/reset usage limits openai cancel");
        assert!(!app.usage_reset.cancelled);
        assert!(app.usage_reset.receiver.is_some());
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("cannot be cancelled")
        );
    }
}
