use super::*;

// A continuation shares the user turn's clock, not the previous response's
// finalization step. A provider may not send a connection phase until it has
// output, so leave that step as soon as the next request is known.
pub(super) fn begin_followup_wait(app: &mut App) -> bool {
    if !app.is_processing || !app.stream_message_ended {
        return false;
    }
    app.stream_message_ended = false;
    if app
        .status_detail
        .as_deref()
        .and_then(crate::protocol::parse_turn_step_detail)
        .is_some()
    {
        app.status_detail = None;
    }
    if !matches!(app.status, ProcessingStatus::Streaming) {
        return false;
    }
    app.connection_phase_started = Some(Instant::now());
    app.status = ProcessingStatus::Connecting(crate::message::ConnectionPhase::WaitingForResponse);
    true
}

pub(super) fn reported_tier(app: &mut App, requested: Option<String>, tier: String) -> bool {
    // `auto` is an unresolved routing policy, not the tier ultimately
    // used for a response. It can precede a resolved `default` report
    // on every request. Do not turn that into a mismatch, replace a
    // resolved report, or consume an explicit confirmation request.
    if tier == "auto" {
        return false;
    }
    if !app.cost.remote_call.closed {
        app.cost.remote_call.tier = Some(tier.clone());
        if app.cost.remote_call.prior_total.is_some() {
            app.reprice_remote_call();
        }
    }
    // An older in-flight response must not confirm a newly requested tier.
    if app_mod::service_tier_display_label(requested.as_deref().unwrap_or("default"))
        != app_mod::service_tier_display_label(
            app.remote_service_tier.as_deref().unwrap_or("default"),
        )
    {
        return false;
    }
    let report = (requested.clone(), tier.clone());
    let pending = std::mem::take(&mut app.remote_service_tier_confirmation_pending);
    if app.remote_reported_service_tier.as_ref() == Some(&report) && !pending {
        return false;
    }
    app.remote_reported_service_tier = Some(report);
    let requested_label = requested.as_deref().unwrap_or("default");
    let matches = requested_label == tier
        || (matches!(requested_label, "priority" | "fast")
            && matches!(tier.as_str(), "priority" | "fast"))
        || (matches!(requested_label, "off" | "auto" | "default")
            && matches!(tier.as_str(), "default" | "standard"));
    // Keep the badge current on every report, but only interrupt the
    // transcript when confirming an explicit speed change.
    if pending {
        let message = if matches {
            format!("Provider reports service tier: {tier}.")
        } else {
            format!(
                "Requested {requested_label}, but provider reports {tier}. Requested speed is not confirmed."
            )
        };
        app.push_display_message(DisplayMessage::system(message.clone()));
        app.set_status_notice(message);
    }
    true
}
