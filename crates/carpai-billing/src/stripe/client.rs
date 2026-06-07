//! Stripe API client wrapper

use async_stripe::Client;
use tracing::info;

pub struct StripeClient {
    client: Client,
}

impl StripeClient {
    pub fn new(secret_key: String) -> Self {
        info!("Stripe client initialized");
        Self {
            client: Client::new(secret_key),
        }
    }

    pub fn inner(&self) -> &Client {
        &self.client
    }
}
