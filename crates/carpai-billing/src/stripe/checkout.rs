//! Stripe Checkout Session

use super::client::StripeClient;
use anyhow::Result;
use async_stripe::{
    CheckoutSession, CreateCheckoutSession, CreateCheckoutSessionLineItems,
    CreateCheckoutSessionMode,
};

pub async fn create_checkout_session(
    client: &StripeClient,
    customer_id: &str,
    price_id: &str,
    success_url: &str,
    cancel_url: &str,
) -> Result<String> {
    let session = CheckoutSession::create(
        client.inner(),
        CreateCheckoutSession {
            customer: Some(customer_id.to_string()),
            line_items: Some(vec![CreateCheckoutSessionLineItems {
                price: Some(price_id.to_string()),
                quantity: Some(1),
                ..Default::default()
            }]),
            mode: Some(CreateCheckoutSessionMode::Subscription),
            success_url: Some(success_url.to_string()),
            cancel_url: Some(cancel_url.to_string()),
            ..Default::default()
        },
    )
    .await?;

    Ok(session.url.unwrap_or_default())
}
