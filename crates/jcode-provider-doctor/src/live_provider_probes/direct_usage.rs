//! Only the three direct /chat/completions probes bypass Provider::complete.
//! Accumulate snapshots here and record once, before checking the test answer.
use super::{Call, Probe, ResolvedOpenAiCompatibleProfile, normalize_openai_compatible_model_id};
use jcode_base::live_tests::LiveVerificationStage;
use jcode_base::message::CacheWriteTtls;
use jcode_base::provider_activity::{self, ResponseUsage, UsageDestination};
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

fn source_key(profile: &ResolvedOpenAiCompatibleProfile, api_key: &str) -> Option<String> {
    let id = profile.id.as_str();
    if api_key.trim().is_empty()
        || provider_activity::subscription_profile(id)
        || (id == "zai" && profile.api_base.contains("/coding/"))
        || jcode_base::model_pricing::api_base_is_local(&profile.api_base)
        || profile.api_key_env == jcode_base::auth::muse::API_KEY_ENV
        || (profile
            .api_key_env
            .eq_ignore_ascii_case(jcode_base::subscription_catalog::JCODE_API_KEY_ENV)
            && profile.api_base.trim_end_matches('/')
                == jcode_base::subscription_catalog::DEFAULT_JCODE_API_BASE)
    {
        return None;
    }
    Some(provider_activity::profile_source_key(id))
}

/// JSON counters can arrive in separate SSE frames. Preserve earlier fields
/// when a later frame omits them, but never sum cumulative snapshots or aliases.
fn merge(target: &mut Value, update: &Value) {
    if let Some(fields) = update.as_object() {
        if !target.is_object() {
            *target = json!({});
        }
        for (name, value) in fields {
            merge(&mut target[name], value);
        }
    } else if !update.is_null() {
        target.clone_from(update);
    }
}

#[derive(Default)]
pub(super) struct Completion {
    usage: Value,
    cost: Option<f64>,
    model: Option<String>,
    tier: Option<String>,
    upstream: Option<String>,
    accepted: bool,
    rejected: bool,
}

impl Completion {
    pub fn observe(&mut self, frame: &Value) {
        if let Some(usage) = frame.get("usage").filter(|v| v.is_object()) {
            merge(&mut self.usage, usage);
        }
        if let Some(cost) = [frame.get("cost"), frame.pointer("/usage/cost")]
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .find(|n| n.is_finite() && *n >= 0.0)
        {
            self.cost = Some(cost);
        }
        for (field, target) in [
            ("model", &mut self.model),
            ("provider", &mut self.upstream),
            ("service_tier", &mut self.tier),
        ] {
            if let Some(value) = frame
                .get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && (field != "service_tier" || *s != "auto"))
            {
                *target = Some(value.to_owned());
            }
        }
        let finish = frame
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str);
        self.rejected |=
            finish == Some("error") || frame.get("error").is_some_and(|v| !v.is_null());
        self.accepted |= frame
            .pointer("/choices/0/message")
            .is_some_and(Value::is_object)
            || finish.is_some_and(|s| !s.trim().is_empty());
    }

    fn call(&self) -> Call {
        let count = |path| self.usage.pointer(path).and_then(Value::as_u64);
        let read = count("/cached_tokens")
            .or_else(|| count("/prompt_tokens_details/cached_tokens"))
            .or_else(|| count("/input_tokens_details/cached_tokens"))
            .or_else(|| count("/cache_read_input_tokens"));
        let ttls = count("/cache_creation/ephemeral_5m_input_tokens")
            .zip(count("/cache_creation/ephemeral_1h_input_tokens"))
            .map(|(five_minutes, one_hour)| CacheWriteTtls {
                five_minutes,
                one_hour,
            });
        let write = count("/cache_creation_input_tokens")
            .or_else(|| count("/prompt_tokens_details/cache_write_tokens"))
            .or_else(|| count("/input_tokens_details/cache_write_tokens"))
            .or_else(|| count("/cache_write_tokens"))
            .or_else(|| ttls.and_then(|t| t.five_minutes.checked_add(t.one_hour)));
        // Chat completions prompt_tokens is inclusive. A raw Anthropic-style
        // input_tokens plus separate cache buckets is a fresh-token count.
        let output = count("/completion_tokens").or_else(|| count("/output_tokens"));
        let total = count("/total_tokens");
        let input = count("/prompt_tokens").or_else(|| {
            let input = count("/input_tokens")?;
            let inclusive = self
                .usage
                .get("input_tokens_details")
                .is_some_and(Value::is_object)
                || total.is_some_and(|n| output.and_then(|o| input.checked_add(o)) == Some(n));
            if !inclusive
                && (count("/cache_read_input_tokens").is_some()
                    || count("/cache_creation_input_tokens").is_some()
                    || ttls.is_some())
            {
                input
                    .checked_add(read.unwrap_or(0))?
                    .checked_add(write.unwrap_or(0))
            } else {
                Some(input)
            }
        });
        Call {
            counts: ResponseUsage {
                input,
                output,
                read,
                write,
                ttls,
            },
            total,
            reported_usd: self.cost,
            accepted: self.accepted && !self.rejected,
            metered: None,
        }
    }

    pub async fn record(
        &self,
        probe: &mut Probe<'_>,
        profile: &ResolvedOpenAiCompatibleProfile,
        api_key: &str,
        requested: &str,
    ) {
        let mut call = self.call();
        if !call.observed() {
            return;
        }
        if let Some(key) = source_key(profile, api_key) {
            let mut model = normalize_openai_compatible_model_id(
                profile,
                self.model.as_deref().unwrap_or(requested),
            );
            if key == "openrouter"
                && let Some(upstream) = &self.upstream
            {
                model = format!("{model}@{upstream}");
            }
            let mut counts = call.counts;
            if key == "claude:api-key" {
                // The native alias uses split pricing despite the inclusive wire prompt.
                counts.input = counts.input.and_then(|input| {
                    input
                        .checked_sub(counts.read.unwrap_or(0))?
                        .checked_sub(counts.write.unwrap_or(0))
                });
            }
            if let Some(event) = UsageDestination::ApiKey(key)
                .record(&model, self.tier.as_deref(), counts)
                .await
            {
                call.observe(&event);
            }
        }
        probe.record(&call, false);
    }

    pub fn evidence(self, mut stage: LiveVerificationStage) -> LiveVerificationStage {
        if !self.usage.is_null() {
            stage = stage.with_evidence("usage", self.usage);
        }
        if let Some(cost) = self.cost {
            stage = stage.with_evidence("cost", json!(cost));
        }
        stage
    }
}

#[derive(Default)]
pub(super) struct Stream {
    pub completion: Completion,
    pub content: String,
    pub chunks: usize,
    pub finish_reason: Value,
}

impl Stream {
    pub fn parse(&mut self, text: &str) -> serde_json::Result<()> {
        for data in text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("data:"))
            .map(str::trim)
        {
            if data == "[DONE]" {
                self.completion.accepted |= !self.content.is_empty();
                break;
            }
            if data.is_empty() {
                continue;
            }
            let frame: Value = serde_json::from_str(data)?;
            self.chunks += 1;
            self.completion.observe(&frame);
            if let Some(part) = frame
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
            {
                self.content.push_str(part);
            }
            if let Some(reason) = frame
                .pointer("/choices/0/finish_reason")
                .filter(|reason| !reason.is_null())
            {
                self.finish_reason.clone_from(reason);
            }
        }
        Ok(())
    }
}
