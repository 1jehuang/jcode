//! Core billing types — subscription plans, invoices, metered usage

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Subscription plan tier
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PlanTier {
    Free,
    Pro,
    Enterprise,
}

/// Subscription plan with pricing
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubscriptionPlan {
    pub id: String,
    pub name: String,
    pub tier: PlanTier,
    pub price_monthly_usd: u32,
    pub price_yearly_usd: u32,
    pub stripe_price_id_monthly: Option<String>,
    pub stripe_price_id_yearly: Option<String>,
    pub features: Vec<String>,
    pub limits: UsageLimits,
}

/// Usage limits for a plan tier
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageLimits {
    pub max_tokens_per_month: u64,
    pub max_requests_per_hour: u32,
    pub max_concurrent_sessions: u32,
    pub max_users_per_org: u32,
    pub allowed_models: Vec<String>,
}

/// Subscription status
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SubscriptionStatus {
    Active,
    PastDue,
    Canceled,
    Trialing,
    Incomplete,
    Unpaid,
}

/// Active subscription for an org/user
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subscription {
    pub id: Uuid,
    pub org_id: Uuid,
    pub plan_id: String,
    pub status: SubscriptionStatus,
    pub stripe_subscription_id: Option<String>,
    pub stripe_customer_id: Option<String>,
    pub current_period_start: DateTime<Utc>,
    pub current_period_end: DateTime<Utc>,
    pub cancel_at_period_end: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Billing period for metered usage
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BillingPeriod {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub closed: bool,
}

/// Invoice model
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invoice {
    pub id: Uuid,
    pub org_id: Uuid,
    pub subscription_id: Uuid,
    pub stripe_invoice_id: Option<String>,
    pub status: InvoiceStatus,
    pub amount_usd: f64,
    pub currency: String,
    pub period_start: DateTime<Utc>,
    pub period_end: DateTime<Utc>,
    pub line_items: Vec<InvoiceLineItem>,
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum InvoiceStatus {
    Draft,
    Open,
    Paid,
    Void,
    Uncollectible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvoiceLineItem {
    pub description: String,
    pub quantity: f64,
    pub unit: String,
    pub unit_price_usd: f64,
    pub amount_usd: f64,
}

/// Payment method summary
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentMethod {
    pub id: String,
    pub org_id: Uuid,
    pub card_brand: Option<String>,
    pub card_last4: Option<String>,
    pub card_exp_month: Option<u32>,
    pub card_exp_year: Option<u32>,
    pub is_default: bool,
    pub created_at: DateTime<Utc>,
}

/// Metered usage entry (single chargeable event)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeteredUsage {
    pub id: Uuid,
    pub org_id: Uuid,
    pub user_id: Option<Uuid>,
    pub model_name: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
    pub recorded_at: DateTime<Utc>,
}

/// Cost breakdown by dimension
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageCostBreakdown {
    pub total_cost_usd: f64,
    pub by_model: Vec<ModelCost>,
    pub period: BillingPeriod,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCost {
    pub model_name: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
}
