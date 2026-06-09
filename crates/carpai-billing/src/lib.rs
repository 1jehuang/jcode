//! # CarpAI Billing — Stripe + Metered Usage
//!
//! ## Modules
//! - `types`: Core billing types (SubscriptionPlan, Invoice, MeteredUsage)
//! - `plans`: Subscription plan definitions and pricing
//! - `stripe/`: Stripe client, checkout, webhook, customer, subscription
//! - `metering`: Usage-based cost calculation
//! - `invoice`: Invoice generation and storage

pub mod types;
pub mod plans;
pub mod stripe;
pub mod metering;
pub mod invoice;

// Re-exports
pub use types::{
    BillingPeriod, Invoice, InvoiceStatus, MeteredUsage, PaymentMethod, Subscription,
    SubscriptionPlan, SubscriptionStatus, UsageCostBreakdown,
};
pub use plans::{PLAN_ENTERPRISE, PLAN_FREE, PLAN_PRO};
pub use types::PlanTier;
pub use metering::MeteringEngine;
pub use stripe::BillingClient;
pub use invoice::InvoiceGenerator;
