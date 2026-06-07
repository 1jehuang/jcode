//! Stripe Customer management

use super::client::StripeClient;
use anyhow::Result;
use async_stripe::{CreateCustomer, Customer};

pub async fn ensure_customer(
    client: &StripeClient,
    org_id: &str,
    email: &str,
    name: &str,
) -> Result<String> {
    let customer = Customer::create(
        client.inner(),
        CreateCustomer {
            email: Some(email.to_string()),
            name: Some(name.to_string()),
            metadata: Some(
                [("org_id".to_string(), org_id.to_string())]
                    .into_iter()
                    .collect(),
            ),
            ..Default::default()
        },
    )
    .await?;

    Ok(customer.id.to_string())
}
