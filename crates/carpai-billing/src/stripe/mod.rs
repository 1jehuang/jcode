//! Stripe integration module

pub mod client;
pub mod checkout;
pub mod webhook;
pub mod customer;
pub mod subscription;

use crate::types::Subscription;
use anyhow::Result;

/// Unified billing client — wraps Stripe + local DB
pub struct BillingClient {
    stripe: client::StripeClient,
}

impl BillingClient {
    pub fn new(secret_key: String) -> Self {
        Self {
            stripe: client::StripeClient::new(secret_key),
        }
    }

    /// Create a checkout session for subscribing
    pub async fn create_checkout(
        &self,
        customer_id: &str,
        price_id: &str,
        success_url: &str,
        cancel_url: &str,
    ) -> Result<String> {
        checkout::create_checkout_session(
            &self.stripe,
            customer_id,
            price_id,
            success_url,
            cancel_url,
        )
        .await
    }

    /// Create or retrieve a Stripe customer
    pub async fn ensure_customer(
        &self,
        org_id: &str,
        email: &str,
        name: &str,
    ) -> Result<String> {
        customer::ensure_customer(&self.stripe, org_id, email, name).await
    }

    /// Get subscription from Stripe
    pub async fn get_subscription(
        &self,
        subscription_id: &str,
    ) -> Result<Subscription> {
        subscription::get_subscription(&self.stripe, subscription_id).await
    }

    /// Handle incoming Stripe webhook event
    pub async fn handle_webhook(
        &self,
        payload: &str,
        signature: &str,
        webhook_secret: &str,
    ) -> Result<webhook::WebhookEvent> {
        webhook::handle_event(&self.stripe, payload, signature, webhook_secret).await
    }
}
