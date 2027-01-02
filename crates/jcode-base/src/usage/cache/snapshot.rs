use super::*;

pub(in crate::usage) fn openai_snapshot_from_usage(
    label: String,
    email: Option<String>,
    usage: &OpenAIUsageData,
) -> AccountUsageSnapshot {
    let five_hour_ratio = usage.five_hour.as_ref().map(|window| window.usage_ratio);
    let seven_day_ratio = usage.seven_day.as_ref().map(|window| window.usage_ratio);
    let exhausted = openai_known_exhausted(usage);
    let five_hour_resets_at = usage.five_hour.as_ref().and_then(|w| w.resets_at.clone());
    let seven_day_resets_at = usage.seven_day.as_ref().and_then(|w| w.resets_at.clone());

    AccountUsageSnapshot {
        additional_windows: usage
            .spark
            .iter()
            .chain(usage.additional_windows.iter())
            .map(|window| jcode_protocol::AccountUsageWindow {
                label: window.name.trim_end_matches(" window").to_string(),
                usage_ratio: window.usage_ratio,
                resets_at: window.resets_at.clone(),
            })
            .collect(),
        label,
        email,
        exhausted,
        primary_label: usage
            .five_hour
            .as_ref()
            .map(|window| window.name.trim_end_matches(" window").to_string()),
        five_hour_ratio,
        secondary_label: usage
            .seven_day
            .as_ref()
            .map(|window| window.name.trim_end_matches(" window").to_string()),
        seven_day_ratio,
        resets_at: five_hour_resets_at
            .clone()
            .or_else(|| seven_day_resets_at.clone()),
        five_hour_resets_at,
        seven_day_resets_at,
        error: usage.last_error.clone(),
    }
}

pub(in crate::usage) fn anthropic_snapshot_from_usage(
    label: String,
    email: Option<String>,
    usage: &UsageData,
) -> AccountUsageSnapshot {
    // Error timestamps alone are not evidence of known quota: failed first
    // probes contain default zeroes. Only a real last-good sample with a
    // still-open, explicitly dated window is safe to show as stale.
    let ratio = |value: f32, reset: Option<&str>| {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return None;
        }
        let future_reset = reset_in_future(reset);
        if usage.last_error.is_none() {
            // A success can remain cached across a reset while polling backs
            // off. Never route or display the rolled-over window as current.
            return (reset.is_none() || future_reset).then_some(value);
        }
        (usage.last_success_at.is_some() && usage.fetched_at.is_some() && future_reset)
            .then_some(value)
    };
    let five_hour_ratio = ratio(usage.five_hour, usage.five_hour_resets_at.as_deref());
    let seven_day_ratio = ratio(usage.seven_day, usage.seven_day_resets_at.as_deref());
    AccountUsageSnapshot {
        additional_windows: usage
            .model_scoped
            .iter()
            .filter_map(|window| {
                Some(jcode_protocol::AccountUsageWindow {
                    label: format!("{} 7d", window.model_name),
                    usage_ratio: ratio(window.utilization, window.resets_at.as_deref())?,
                    resets_at: window.resets_at.clone(),
                })
            })
            .chain(
                usage
                    .seven_day_opus
                    .filter(|_| {
                        !usage
                            .model_scoped
                            .iter()
                            .any(|window| window.model_name.eq_ignore_ascii_case("opus"))
                    })
                    .and_then(|value| {
                        Some(jcode_protocol::AccountUsageWindow {
                            label: "Opus 7d".into(),
                            usage_ratio: ratio(value, usage.seven_day_resets_at.as_deref())?,
                            resets_at: usage.seven_day_resets_at.clone(),
                        })
                    }),
            )
            .collect(),
        label,
        email,
        exhausted: usage.last_error.is_none()
            && [five_hour_ratio, seven_day_ratio]
                .into_iter()
                .flatten()
                .any(|ratio| ratio >= 0.99),
        primary_label: Some("5h".to_string()),
        five_hour_ratio,
        secondary_label: Some("7d".to_string()),
        seven_day_ratio,
        five_hour_resets_at: five_hour_ratio.and(usage.five_hour_resets_at.clone()),
        seven_day_resets_at: seven_day_ratio.and(usage.seven_day_resets_at.clone()),
        resets_at: five_hour_ratio
            .and(usage.five_hour_resets_at.clone())
            .or_else(|| seven_day_ratio.and(usage.seven_day_resets_at.clone())),
        error: crate::usage::usage_error_with_retry(usage.last_error.clone(), usage.refresh_after),
    }
}
