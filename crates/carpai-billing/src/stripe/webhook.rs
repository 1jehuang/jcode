//! Stripe Webhook event handling

use super::client::StripeClient;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WebhookEvent {
    #[serde(rename = "checkout.session.completed")]
    CheckoutCompleted { customer_id: String, subscription_id: String },
    #[serde(rename = "customer.subscription.updated")]
    SubscriptionUpdated { subscription_id: String, status: String },
    #[serde(rename = "customer.subscription.deleted")]
    SubscriptionDeleted { subscription_id: String },
    #[serde(rename = "invoice.paid")]
    InvoicePaid { invoice_id: String, amount_paid: i64 },
    #[serde(rename = "invoice.payment_failed")]
    InvoicePaymentFailed { invoice_id: String },
    #[serde(other)]
    Unknown,
}

pub async fn handle_event(
    _client: &StripeClient,
    payload: &str,
    _signature: &str,
    _webhook_secret: &str,
) -> Result<WebhookEvent> {
    // Parse the JSON payload
    let event: WebhookEvent = serde_json::from_str(payload)?;
    Ok(event)
}
