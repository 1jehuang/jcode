//! Subscription plan definitions and pricing

use crate::types::{PlanTier, SubscriptionPlan, UsageLimits};

/// Free plan — 5 users, 500K tokens/month, 10 RPM
pub const PLAN_FREE: SubscriptionPlan = SubscriptionPlan {
    id: "plan_free",
    name: "Free",
    tier: PlanTier::Free,
    price_monthly_usd: 0,
    price_yearly_usd: 0,
    stripe_price_id_monthly: None,
    stripe_price_id_yearly: None,
    features: vec![
        "Up to 5 team members",
        "500K tokens/month",
        "10 requests/minute",
        "Community support",
        "Single workspace",
    ],
    limits: UsageLimits {
        max_tokens_per_month: 500_000,
        max_requests_per_hour: 600,
        max_concurrent_sessions: 5,
        max_users_per_org: 5,
        allowed_models: vec!["carpai-base".into()],
    },
};

/// Pro plan — 25 users, 5M tokens/month, 60 RPM
pub const PLAN_PRO: SubscriptionPlan = SubscriptionPlan {
    id: "plan_pro",
    name: "Pro",
    tier: PlanTier::Pro,
    price_monthly_usd: 29,
    price_yearly_usd: 290,
    stripe_price_id_monthly: Some("price_pro_monthly"),
    stripe_price_id_yearly: Some("price_pro_yearly"),
    features: vec![
        "Up to 25 team members",
        "5M tokens/month",
        "60 requests/minute",
        "Email support",
        "Multi-workspace",
        "Advanced code analysis",
        "Custom skills",
    ],
    limits: UsageLimits {
        max_tokens_per_month: 5_000_000,
        max_requests_per_hour: 3_600,
        max_concurrent_sessions: 25,
        max_users_per_org: 25,
        allowed_models: vec![
            "carpai-base".into(),
            "carpai-pro".into(),
            "claude-sonnet".into(),
        ],
    },
};

/// Enterprise plan — unlimited users, custom tokens, custom RPM
pub const PLAN_ENTERPRISE: SubscriptionPlan = SubscriptionPlan {
    id: "plan_enterprise",
    name: "Enterprise",
    tier: PlanTier::Enterprise,
    price_monthly_usd: 199,
    price_yearly_usd: 1990,
    stripe_price_id_monthly: Some("price_enterprise_monthly"),
    stripe_price_id_yearly: Some("price_enterprise_yearly"),
    features: vec![
        "Unlimited team members",
        "Custom token limits",
        "Custom rate limits",
        "Priority support",
        "SSO / SAML",
        "Audit logs",
        "GDPR / HIPAA compliance",
        "On-premises deployment",
        "Dedicated infrastructure",
        "Custom model fine-tuning",
    ],
    limits: UsageLimits {
        max_tokens_per_month: u64::MAX,
        max_requests_per_hour: u32::MAX,
        max_concurrent_sessions: u32::MAX,
        max_users_per_org: u32::MAX,
        allowed_models: vec![
            "carpai-base".into(),
            "carpai-pro".into(),
            "claude-sonnet".into(),
            "claude-opus".into(),
            "gpt-4".into(),
            "custom-fine-tuned".into(),
        ],
    },
};

/// Get a plan by its ID
pub fn get_plan(plan_id: &str) -> Option<&'static SubscriptionPlan> {
    match plan_id {
        "plan_free" => Some(&PLAN_FREE),
        "plan_pro" => Some(&PLAN_PRO),
        "plan_enterprise" => Some(&PLAN_ENTERPRISE),
        _ => None,
    }
}

/// All available plans (returns owned clones — safe for any context)
pub fn all_plans() -> Vec<SubscriptionPlan> {
    vec![PLAN_FREE.clone(), PLAN_PRO.clone(), PLAN_ENTERPRISE.clone()]
}
