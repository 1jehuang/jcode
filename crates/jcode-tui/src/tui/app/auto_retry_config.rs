use super::*;

impl App {
    /// Default auto-retry attempt budget when no per-provider or global
    /// override is configured. The effective budget is resolved at call time
    /// by `effective_auto_retry_max_attempts`; this is the fallback baseline
    /// (and the cap used by the automatic-failover target limiter).
    pub(crate) const AUTO_RETRY_MAX_ATTEMPTS: u8 = 3;

    /// Resolve the config key of the provider profile whose auto-retry
    /// overrides apply to the active turn.
    ///
    /// Local mode reads `session.provider_key`, set at session start and kept
    /// current by the local model-switch paths. Remote mode cannot: a
    /// server-side `/model` switch updates `remote_provider_name` but never
    /// `session.provider_key`, so that key keeps naming the launch-time
    /// provider (greptile 4307529097). When the server has reported a provider
    /// name, derive the profile key from it instead: a catalog profile display
    /// name (e.g. "NVIDIA NIM" -> `nvidia-nim`) or a named `[providers.<id>]`
    /// key resolves directly, and a canonical provider name (e.g. "Claude" ->
    /// `claude`) through the session-key vocabulary.
    ///
    /// The canonical map is inlined rather than reusing
    /// `derive_session_provider_key`, because that function consults the
    /// client process's provider env vars first (`JCODE_RUNTIME_PROVIDER`,
    /// `JCODE_OPENROUTER_CACHE_NAMESPACE`, ...). In remote mode those describe
    /// the client's local provider stack, not the server-side session, so they
    /// would poison the mapping (a client that last used DeepSeek locally would
    /// resolve a remote "Claude" to `deepseek`).
    pub(crate) fn auto_retry_provider_profile_key(&self) -> Option<String> {
        let remote_name = self
            .is_remote
            .then_some(self.remote_provider_name.as_deref())
            .flatten()
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let Some(remote_name) = remote_name else {
            return self.session.provider_key.clone();
        };
        // Matches by display name ("NVIDIA NIM") and by profile id
        // (`nvidia-nim`, the shape `remote_header_hint` stores).
        if let Some(profile_id) =
            crate::provider_catalog::openai_compatible_profile_id_for_display_name(remote_name)
        {
            return Some(profile_id.to_string());
        }
        // A named `[providers.<id>]` section id reported verbatim. Checked
        // before the canonical map so a deliberately configured id wins over
        // inference; the map's verbatim arm below still catches lowercase ids.
        if crate::config::config().providers.contains_key(remote_name) {
            return Some(remote_name.to_string());
        }
        let normalized = remote_name.to_ascii_lowercase();
        let key = match normalized.as_str() {
            "jcode" | "jcode subscription" => "jcode",
            "anthropic" | "claude" | "claude cli" => "claude",
            "openai" => "openai",
            // The Azure slot reports its display name, while the local session
            // key is the profile id.
            "azure openai" => "azure-openai",
            "github copilot" | "copilot" => "copilot",
            "openrouter" => "openrouter",
            "cursor" => "cursor",
            "gemini" | "google" => "gemini",
            "antigravity" => "antigravity",
            "bedrock" | "aws bedrock" => "bedrock",
            // Unknown label ("OpenAI-compatible", ...): keep the lowercased
            // label as the key so a matching `[providers.<id>]` section (ids
            // are lowercase) still applies; the callers' profile lookup
            // decides the rest.
            other => other,
        };
        Some(key.to_string())
    }

    /// Resolve the effective auto-retry base delay for the active provider.
    /// Uses the named provider profile override, then the env-resolved global
    /// `[provider]` value. Reading the live config (instead of a value snapshotted
    /// at construction) means a config.toml edit or env change applies to the
    /// next retry without an app restart, matching how the per-profile overrides
    /// already behave.
    pub(crate) fn effective_auto_retry_base_delay_secs(&self) -> u64 {
        if let Some(key) = self.auto_retry_provider_profile_key()
            && let Some(profile) = crate::config::config().providers.get(&key)
            && let Some(override_val) = profile.auto_retry_base_delay_secs
        {
            return jcode_config_types::clamp_auto_retry_base_delay_secs(override_val);
        }
        jcode_config_types::clamp_auto_retry_base_delay_secs(
            crate::config::config().provider.auto_retry_base_delay_secs,
        )
    }

    /// Resolve whether auto-retry is enabled for the active provider.
    /// Uses the named provider profile override, then the env-resolved global
    /// `[provider]` value. Live config read: config.toml edits and env changes
    /// apply to the running session without a restart.
    pub(crate) fn effective_auto_retry_enabled(&self) -> bool {
        if let Some(key) = self.auto_retry_provider_profile_key()
            && let Some(profile) = crate::config::config().providers.get(&key)
            && let Some(override_val) = profile.auto_retry_enabled
        {
            return override_val;
        }
        crate::config::config().provider.auto_retry_enabled
    }

    /// Resolve the effective auto-retry max attempts for the active provider.
    /// Uses the named provider profile override, then the env-resolved global
    /// `[provider]` value. Live config read: config.toml edits and env changes
    /// apply to the running session without a restart.
    pub(crate) fn effective_auto_retry_max_attempts(&self) -> u8 {
        if let Some(key) = self.auto_retry_provider_profile_key()
            && let Some(profile) = crate::config::config().providers.get(&key)
            && let Some(override_val) = profile.auto_retry_max_attempts
        {
            return override_val;
        }
        crate::config::config().provider.auto_retry_max_attempts
    }

    /// Honor the configured auto-retry gate around the upstream retry
    /// scheduler: a disabled setting never arms a new hold.
    pub(super) fn schedule_pending_remote_retry_gated(&mut self, reason: &str) -> bool {
        if !self.effective_auto_retry_enabled() {
            return false;
        }
        self.schedule_pending_remote_retry_with_limit(
            reason,
            self.effective_auto_retry_max_attempts(),
        )
    }
}

/// Auto-retry was disabled after a turn was already held for resend.
/// The queued turn will never resend automatically; keep its payload as
/// held input the user must act on instead of dropping it.
/// `restore_failed_input_to_box` keeps any draft the user started meanwhile.
pub(super) fn drop_pending_remote_retry(app: &mut App) -> bool {
    let mut pending = app.rate_limit_pending_message.take();
    // The armed hold is being torn down with the pending turn; a stale reset
    // deadline without a pending message is disarmed anyway on the next tick.
    app.rate_limit_reset = None;
    let pending_is_hidden_reminder = pending.as_ref().is_some_and(|pending| {
        // `is_system` alone cannot decide disposability: a dispatched queued
        // follow-up is also `is_system`, and `process_remote_followups` can
        // hand it a `system_reminder` alongside its human text. Only shapes
        // with no human payload are disposable here: empty content (the
        // hidden reminder carrier), poke-only content (machine-owned
        // continuation the poke loop re-arms), and no images. Anything else
        // is human input the queue owns and must survive (greptile
        // PRRT_kwDOQz8JRs7J84jd).
        let human_text =
            !pending.content.trim().is_empty() && !commands::is_poke_message(&pending.content);
        pending.is_system && pending.images.is_empty() && !human_text
    });
    match (pending.take(), pending_is_hidden_reminder) {
        (None, _) => {}
        (Some(_), true) => {
            app.rate_limit_pending_message = None;
        }
        (Some(pending), false) if pending.is_system => {
            // A dispatched queued human follow-up (`is_system` with user
            // text and/or images): `last_submitted_input` was never
            // populated for queued sends, so the restore path cannot
            // recover it. Keep it as one held record, NOT on
            // `queued_messages`: that queue is the automatic send path
            // (`process_remote_followups` drains it whenever the client is
            // idle and resends with `retry_attempts = 0`, no delay, no
            // attempt limit), which is exactly the resend loop auto-retry
            // being disabled promised to prevent (greptile
            // PRRT_kwDOQz8JRs7KIdGY). The user resends when ready.
            // The composer merge is wrong for this payload: restoring the
            // text into the box but appending its image markers to whatever
            // draft the user typed meanwhile sends unrelated images with
            // that draft. `hold_hosted_input` keeps text and images in one
            // record, separate from the draft until the user recalls it
            // (greptile PRRT_kwDOQz8JRs7KJK1-).
            // The reminder riding along with the failed turn is dropped:
            // requeueing it in `hidden_queued_system_messages` would let the
            // followup drain auto-send a continuation turn anyway, and the
            // failed turn's error already invalidated that continuation.
            app.hold_hosted_input(pending.content, pending.images);
        }
        (Some(pending), false) => {
            // A newer draft owns the composer. Restoring this payload would
            // append the failed prompt's image markers to that unrelated text,
            // so the next send carries images it never asked for. Hold the
            // failed prompt and its images together instead, until the user
            // recalls them (greptile PRRT for the auto-retry-disabled path).
            let composer_occupied = !app.input.is_empty()
                || app.pending_images.iter().any(|(_, data)| !data.is_empty());
            if composer_occupied && !pending.images.is_empty() {
                app.hold_hosted_input(pending.content, pending.images);
            } else {
                // Full restore: `restore_terminal_remote_retry_input` puts the
                // text and the consumed image attachments back so the user can
                // resend.
                app.rate_limit_pending_message = Some(pending);
                app.restore_terminal_remote_retry_input();
            }
        }
    }
    if matches!(app.status, ProcessingStatus::WaitingForNetwork { .. }) {
        app.status = ProcessingStatus::Idle;
        app.status_detail = None;
    }
    // `restore_terminal_remote_retry_input` already put the failed input
    // back; this catches the system-message paths and keeps any new draft.
    app.restore_failed_input_to_box();
    app.push_display_message(DisplayMessage::system(
        "Auto-retry disabled; not resending pending remote message.".to_string(),
    ));
    true
}
