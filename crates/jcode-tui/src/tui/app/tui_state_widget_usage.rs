//! Widget usage snapshots.

use super::*;

pub(super) fn remote_oauth_widget_usage_for_route(
    provider: crate::tui::info_widget::UsageProvider,
    route_api_method: Option<&str>,
    server_label: Option<&str>,
    quota_rejected: bool,
    output_tps: Option<f32>,
    lookup: impl FnOnce(&str) -> Option<crate::usage::AccountUsageSnapshot>,
) -> crate::tui::info_widget::UsageInfo {
    let snapshot = remote_oauth_account_label(server_label, route_api_method).and_then(lookup);
    remote_oauth_widget_usage(provider, snapshot.as_ref(), quota_rejected, output_tps)
}

pub(super) fn remote_oauth_widget_usage(
    provider: crate::tui::info_widget::UsageProvider,
    snapshot: Option<&crate::usage::AccountUsageSnapshot>,
    quota_rejected: bool,
    output_tps: Option<f32>,
) -> crate::tui::info_widget::UsageInfo {
    use crate::tui::info_widget::UsageInfo;
    let Some(snapshot) = snapshot else {
        return UsageInfo {
            provider,
            output_tps,
            limit_reached: quota_rejected,
            ..Default::default()
        };
    };
    // Older daemons report one unattributed reset. Only use it for a single window.
    let legacy_reset = (snapshot.five_hour_ratio.is_some() != snapshot.seven_day_ratio.is_some())
        .then_some(snapshot.resets_at.as_ref())
        .flatten();
    UsageInfo {
        provider,
        account_hint: snapshot
            .email
            .as_deref()
            .map(crate::tui::app::helpers::mask_email),
        primary_limit_label: snapshot.five_hour_ratio.and(snapshot.primary_label.clone()),
        five_hour: snapshot.five_hour_ratio.unwrap_or(0.0),
        five_hour_resets_at: snapshot
            .five_hour_ratio
            .and(snapshot.five_hour_resets_at.as_ref().or(legacy_reset))
            .cloned(),
        secondary_limit_label: snapshot
            .seven_day_ratio
            .and(snapshot.secondary_label.clone()),
        seven_day: snapshot.seven_day_ratio.unwrap_or(0.0),
        seven_day_resets_at: snapshot
            .seven_day_ratio
            .and(snapshot.seven_day_resets_at.as_ref().or(legacy_reset))
            .cloned(),
        output_tps,
        limit_reached: quota_rejected,
        available: snapshot.error.is_none()
            && (snapshot.five_hour_ratio.is_some() || snapshot.seven_day_ratio.is_some()),
        ..Default::default()
    }
}

impl App {
    /// Masked email of the OAuth account this session's requests use. Comes
    /// from the session's own credential, never the global active login.
    fn widget_account_hint(&self, provider: WidgetProviderKind) -> Option<String> {
        if crate::tui::is_ssh_remote() {
            return None;
        }
        let email = if self.is_remote {
            self.remote_provider_oauth_email
                .as_ref()
                .map(|email| email.as_str().to_string())
        } else if provider == WidgetProviderKind::OpenAI {
            // Same lookup the local OpenAI usage path already performs.
            self.openai_widget_account_email()
        } else {
            None
        };
        email
            .filter(|email| !email.trim().is_empty())
            .map(|email| crate::tui::app::helpers::mask_email(&email))
    }

    pub(super) fn widget_usage_info(
        &self,
        route: WidgetRouteInfo,
        auth_method: crate::tui::info_widget::AuthMethod,
    ) -> Option<crate::tui::info_widget::UsageInfo> {
        let mut info = self.widget_usage_info_inner(route, auth_method)?;
        if self.is_remote && !self.is_replay && !info.available && !info.limit_reached {
            use crate::tui::info_widget::UsageProvider;
            let provider = match info.provider {
                UsageProvider::OpenAI => Some("openai"),
                UsageProvider::Anthropic => Some("claude"),
                _ => None,
            };
            if let Some(provider) = provider
                && let Some(label) = remote_oauth_account_label(
                    self.remote_provider_oauth_account_label.as_deref(),
                    self.remote_credential_route_hint(),
                )
                && let Some(snapshot) = crate::tui::ui::header::startup_limits::for_overview(
                    provider,
                    label,
                    self.remote_provider_oauth_email
                        .as_ref()
                        .map(|email| email.as_str()),
                )
            {
                info = remote_oauth_widget_usage(
                    info.provider,
                    Some(&snapshot),
                    false,
                    info.output_tps,
                );
                info.account_hint = Some("cached".into());
                return Some(info);
            }
        }
        if matches!(
            info.provider,
            crate::tui::info_widget::UsageProvider::OpenAI
                | crate::tui::info_widget::UsageProvider::Anthropic
        ) && let Some(hint) = self.widget_account_hint(route.provider)
        {
            info.account_hint = Some(hint);
        }
        Some(info)
    }

    fn widget_usage_info_inner(
        &self,
        route: WidgetRouteInfo,
        auth_method: crate::tui::info_widget::AuthMethod,
    ) -> Option<crate::tui::info_widget::UsageInfo> {
        let output_tps = if matches!(self.status, ProcessingStatus::Streaming) {
            self.compute_streaming_tps()
        } else {
            None
        };

        // On a resumed session, `token_accounting.total_*` is reset to 0 and the
        // prior usage lives in `remote_total_tokens` (restored from history). Add
        // them so the widget's "in + out" reflects the whole session, mirroring
        // the `/cache` stats path, rather than only tokens seen since resume.
        let (display_input_tokens, display_output_tokens) =
            if let Some((hist_in, hist_out)) = self.remote_total_tokens {
                (
                    hist_in.saturating_add(self.token_accounting.total_input_tokens),
                    hist_out.saturating_add(self.token_accounting.total_output_tokens),
                )
            } else {
                (
                    self.token_accounting.total_input_tokens,
                    self.token_accounting.total_output_tokens,
                )
            };

        let cost_based_usage = || crate::tui::info_widget::UsageInfo {
            provider: crate::tui::info_widget::UsageProvider::CostBased,
            primary_limit_label: None,
            five_hour: 0.0,
            five_hour_resets_at: None,
            secondary_limit_label: None,
            seven_day: 0.0,
            seven_day_resets_at: None,
            spark: None,
            spark_resets_at: None,
            total_cost: self.cost.total_cost + self.streaming.response_output.pending_cost,
            estimated_output_cost: if self.is_processing {
                self.streaming.response_output.estimated_output_cost()
            } else {
                0.0
            },
            input_tokens: display_input_tokens,
            output_tokens: display_output_tokens,
            cache_read_tokens: self.streaming.streaming_cache_read_tokens,
            cache_write_tokens: self.streaming.streaming_cache_creation_tokens,
            output_tps,
            limit_reached: false,
            available: !self.cost.incomplete && !self.cost.remote_call.unpriced,
            account_hint: None,
        };

        // A serverless wrapper can fail over without changing the local active
        // login. Resolve usage only for its served (or explicitly pinned) label.
        if !route.is_remote && self.provider.name() == "serverless" {
            use crate::tui::info_widget::{AuthMethod, UsageProvider};
            use crate::usage::MultiAccountProviderKind;
            let (provider, kind) = match auth_method {
                AuthMethod::AnthropicOAuth => (
                    UsageProvider::Anthropic,
                    MultiAccountProviderKind::Anthropic,
                ),
                AuthMethod::OpenAIOAuth => {
                    (UsageProvider::OpenAI, MultiAccountProviderKind::OpenAI)
                }
                AuthMethod::AnthropicApiKey | AuthMethod::OpenAIApiKey => {
                    return Some(cost_based_usage());
                }
                _ => return None,
            };
            return Some(remote_oauth_widget_usage_for_route(
                provider,
                None,
                self.provider.serving_oauth_account_label().as_deref(),
                provider == UsageProvider::OpenAI && self.usage_reset.openai_quota_rejected,
                output_tps,
                |label| crate::usage::cached_account_usage_status_snapshot(kind, label),
            ));
        }

        match route.provider {
            WidgetProviderKind::Copilot => Some(crate::tui::info_widget::UsageInfo {
                provider: crate::tui::info_widget::UsageProvider::Copilot,
                primary_limit_label: None,
                five_hour: 0.0,
                five_hour_resets_at: None,
                secondary_limit_label: None,
                seven_day: 0.0,
                seven_day_resets_at: None,
                spark: None,
                spark_resets_at: None,
                total_cost: 0.0,
                estimated_output_cost: 0.0,
                input_tokens: display_input_tokens,
                output_tokens: display_output_tokens,
                cache_read_tokens: None,
                cache_write_tokens: None,
                output_tps,
                limit_reached: false,
                available: display_input_tokens > 0 || display_output_tokens > 0,
                account_hint: None,
            }),
            WidgetProviderKind::Anthropic => {
                match auth_method {
                    crate::tui::info_widget::AuthMethod::AnthropicApiKey => {
                        return Some(cost_based_usage());
                    }
                    crate::tui::info_widget::AuthMethod::AnthropicOAuth => {}
                    _ => return None,
                }

                if route.is_remote {
                    // Daemon snapshots are authoritative for the bound account.
                    // Never call get_sync here: even a cache miss can start a
                    // local HTTP refresh with this machine's credentials.
                    return Some(remote_oauth_widget_usage_for_route(
                        crate::tui::info_widget::UsageProvider::Anthropic,
                        self.remote_credential_route_hint(),
                        self.remote_provider_oauth_account_label.as_deref(),
                        false,
                        output_tps,
                        |label| {
                            crate::usage::cached_account_usage_status_snapshot(
                                crate::usage::MultiAccountProviderKind::Anthropic,
                                label,
                            )
                        },
                    ));
                }

                let usage = crate::usage::get_sync();
                Some(crate::tui::info_widget::UsageInfo {
                    provider: crate::tui::info_widget::UsageProvider::Anthropic,
                    primary_limit_label: Some("5-hour".to_string()),
                    five_hour: usage.five_hour,
                    five_hour_resets_at: usage.five_hour_resets_at.clone(),
                    secondary_limit_label: Some("Weekly".to_string()),
                    seven_day: usage.seven_day,
                    seven_day_resets_at: usage.seven_day_resets_at.clone(),
                    spark: None,
                    spark_resets_at: None,
                    total_cost: 0.0,
                    estimated_output_cost: 0.0,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    output_tps,
                    limit_reached: false,
                    available: usage.last_error.is_none(),
                    account_hint: None,
                })
            }
            WidgetProviderKind::OpenAI => {
                match auth_method {
                    crate::tui::info_widget::AuthMethod::OpenAIApiKey => {
                        return Some(cost_based_usage());
                    }
                    crate::tui::info_widget::AuthMethod::OpenAIOAuth => {}
                    _ => return None,
                }

                if route.is_remote {
                    // The header reads the daemon's account cache by route label.
                    // An email lookup here would instead probe this machine's
                    // credentials and can show a different account's windows.
                    return Some(remote_oauth_widget_usage_for_route(
                        crate::tui::info_widget::UsageProvider::OpenAI,
                        self.remote_credential_route_hint(),
                        self.remote_provider_oauth_account_label.as_deref(),
                        self.usage_reset.openai_quota_rejected,
                        output_tps,
                        |label| {
                            crate::usage::cached_account_usage_status_snapshot(
                                crate::usage::MultiAccountProviderKind::OpenAI,
                                label,
                            )
                        },
                    ));
                }

                // The selected route is session-bound, unlike the global
                // active account. Never borrow another login's quota headroom.
                let openai_usage = self
                    .openai_widget_account_email()
                    .map(|email| crate::usage::get_openai_usage_for_email_sync(&email))
                    .unwrap_or_default();
                Some(crate::tui::info_widget::UsageInfo {
                    provider: crate::tui::info_widget::UsageProvider::OpenAI,
                    primary_limit_label: openai_usage
                        .five_hour
                        .as_ref()
                        .map(|window| window.name.trim_end_matches(" window").to_string()),
                    five_hour: openai_usage
                        .five_hour
                        .as_ref()
                        .map(|w| w.usage_ratio)
                        .unwrap_or(0.0),
                    five_hour_resets_at: openai_usage
                        .five_hour
                        .as_ref()
                        .and_then(|w| w.resets_at.clone()),
                    secondary_limit_label: openai_usage
                        .seven_day
                        .as_ref()
                        .map(|window| window.name.trim_end_matches(" window").to_string()),
                    seven_day: openai_usage
                        .seven_day
                        .as_ref()
                        .map(|w| w.usage_ratio)
                        .unwrap_or(0.0),
                    seven_day_resets_at: openai_usage
                        .seven_day
                        .as_ref()
                        .and_then(|w| w.resets_at.clone()),
                    spark: openai_usage.spark.as_ref().map(|w| w.usage_ratio),
                    spark_resets_at: openai_usage
                        .spark
                        .as_ref()
                        .and_then(|w| w.resets_at.clone()),
                    total_cost: 0.0,
                    estimated_output_cost: 0.0,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    output_tps,
                    limit_reached: openai_usage.hard_limit_reached
                        || self.usage_reset.openai_quota_rejected,
                    available: openai_usage.has_limits() && openai_usage.last_error.is_none(),
                    account_hint: None,
                })
            }
            WidgetProviderKind::Gemini => None,
            WidgetProviderKind::OpenRouter => {
                if route.is_remote {
                    return Some(cost_based_usage());
                }

                let runtime_provider = active_runtime_provider_key();
                let transport_state =
                    crate::provider::openrouter::OpenRouterTransportState::from_current_env(
                        runtime_provider.as_deref(),
                    );
                if transport_state.accrues_user_api_key_cost() {
                    Some(cost_based_usage())
                } else {
                    None
                }
            }
            WidgetProviderKind::OpenCode | WidgetProviderKind::CostBasedApiKey => {
                Some(cost_based_usage())
            }
            WidgetProviderKind::Unknown => None,
        }
    }
}
