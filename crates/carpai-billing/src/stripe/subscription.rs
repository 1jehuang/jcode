//! Stripe Subscription sync

use super::client::StripeClient;
use crate::types::{Subscription, SubscriptionStatus};
use anyhow::Result;
use chrono::Utc;
use uuid::Uuid;

pub async fn get_subscription(
    _client: &StripeClient,
    subscription_id: &str,
) -> Result<Subscription> {
    // In production: call Stripe API to get subscription details
    // For now: return a stub (actual integration needs Stripe API keys)
    Ok(Subscription {
        id: Uuid::new_v4(),
        org_id: Uuid::nil(),
        plan_id: "plan_pro".into(),
        status: SubscriptionStatus::Active,
        stripe_subscription_id: Some(subscription_id.to_string()),
        stripe_customer_id: None,
        current_period_start: Utc::now(),
        current_period_end: Utc::now() + chrono::Duration::days(30),
        cancel_at_period_end: false,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    })
}
