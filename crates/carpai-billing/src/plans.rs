//! Subscription plan definitions and pricing

use crate::types::{PlanTier, SubscriptionPlan, UsageLimits};

/// Free plan — 5 users, 500K tokens/month, 10 RPM
pub static PLAN_FREE: SubscriptionPlan = SubscriptionPlan {
    id: String::new(), // Filled by new()
    name: String::new(),
    tier: PlanTier::Free,
    price_monthly_usd: 0,
    price_yearly_usd: 0,
    stripe_price_id_monthly: None,
    stripe_price_id_yearly: None,
    features: Vec::new(),
    limits: UsageLimits {
        max_tokens_per_month: 500_000,
        max_requests_per_hour: 600,
        max_concurrent_sessions: 5,
        max_users_per_org: 5,
        allowed_models: vec![],
    },
};

/// Pro plan — 25 users, 5M tokens/month, 60 RPM
pub static PLAN_PRO: SubscriptionPlan = SubscriptionPlan {
    id: String::new(),
    name: String::new(),
    tier: PlanTier::Pro,
    price_monthly_usd: 29,
    price_yearly_usd: 290,
    stripe_price_id_monthly: None,
    stripe_price_id_yearly: None,
    features: Vec::new(),
    limits: UsageLimits {
        max_tokens_per_month: 5_000_000,
        max_requests_per_hour: 3_600,
        max_concurrent_sessions: 25,
        max_users_per_org: 25,
        allowed_models: vec![],
    },
};

/// Enterprise plan — unlimited users, custom tokens, custom RPM
pub static PLAN_ENTERPRISE: SubscriptionPlan = SubscriptionPlan {
    id: String::new(),
    name: String::new(),
    tier: PlanTier::Enterprise,
    price_monthly_usd: 199,
    price_yearly_usd: 1990,
    stripe_price_id_monthly: None,
    stripe_price_id_yearly: None,
    features: Vec::new(),
    limits: UsageLimits {
        max_tokens_per_month: u64::MAX,
        max_requests_per_hour: u32::MAX,
        max_concurrent_sessions: u32::MAX,
        max_users_per_org: u32::MAX,
        allowed_models: vec![],
    },
};

/// Initialize plan metadata at startup
pub fn init_plans() {
    // Lazy-init Free plan
    let free = &PLAN_FREE as *const SubscriptionPlan as *mut SubscriptionPlan;
    unsafe {
        (*free).id = "plan_free".to_string();
        (*free).name = "Free".to_string();
        (*free).features = vec![
            "Up to 5 team members".to_string(),
            "500K tokens/month".to_string(),
            "10 requests/minute".to_string(),
            "Community support".to_string(),
            "Single workspace".to_string(),
        ];
        (*free).limits = UsageLimits {
            max_tokens_per_month: 500_000,
            max_requests_per_hour: 600,
            max_concurrent_sessions: 5,
            max_users_per_org: 5,
            allowed_models: vec!["carpai-base".to_string()],
        };
    }

    // Lazy-init Pro plan
    let pro = &PLAN_PRO as *const SubscriptionPlan as *mut SubscriptionPlan;
    unsafe {
        (*pro).id = "plan_pro".to_string();
        (*pro).name = "Pro".to_string();
        (*pro).stripe_price_id_monthly = Some("price_pro_monthly".to_string());
        (*pro).stripe_price_id_yearly = Some("price_pro_yearly".to_string());
        (*pro).features = vec![
            "Up to 25 team members".to_string(),
            "5M tokens/month".to_string(),
            "60 requests/minute".to_string(),
            "Email support".to_string(),
            "Multi-workspace".to_string(),
            "Advanced code analysis".to_string(),
            "Custom skills".to_string(),
        ];
        (*pro).limits = UsageLimits {
            max_tokens_per_month: 5_000_000,
            max_requests_per_hour: 3_600,
            max_concurrent_sessions: 25,
            max_users_per_org: 25,
            allowed_models: vec![
                "carpai-base".to_string(),
                "carpai-pro".to_string(),
                "claude-sonnet".to_string(),
            ],
        };
    }

    // Lazy-init Enterprise plan
    let ent = &PLAN_ENTERPRISE as *const SubscriptionPlan as *mut SubscriptionPlan;
    unsafe {
        (*ent).id = "plan_enterprise".to_string();
        (*ent).name = "Enterprise".to_string();
        (*ent).stripe_price_id_monthly = Some("price_enterprise_monthly".to_string());
        (*ent).stripe_price_id_yearly = Some("price_enterprise_yearly".to_string());
        (*ent).features = vec![
            "Unlimited team members".to_string(),
            "Custom token limits".to_string(),
            "Custom rate limits".to_string(),
            "Priority support".to_string(),
            "SSO / SAML".to_string(),
            "Audit logs".to_string(),
            "GDPR / HIPAA compliance".to_string(),
            "On-premises deployment".to_string(),
            "Dedicated infrastructure".to_string(),
            "Custom model fine-tuning".to_string(),
        ];
        (*ent).limits = UsageLimits {
            max_tokens_per_month: u64::MAX,
            max_requests_per_hour: u32::MAX,
            max_concurrent_sessions: u32::MAX,
            max_users_per_org: u32::MAX,
            allowed_models: vec![
                "carpai-base".to_string(),
                "carpai-pro".to_string(),
                "claude-sonnet".to_string(),
                "claude-opus".to_string(),
                "gpt-4".to_string(),
                "custom-fine-tuned".to_string(),
            ],
        };
    }
}

/// Get a plan by its ID — requires init_plans() called first
pub fn get_plan(plan_id: &str) -> Option<&'static SubscriptionPlan> {
    match plan_id {
        "plan_free" => Some(&PLAN_FREE),
        "plan_pro" => Some(&PLAN_PRO),
        "plan_enterprise" => Some(&PLAN_ENTERPRISE),
        _ => None,
    }
}

/// All available plans — requires init_plans() called first
pub fn all_plans() -> Vec<&'static SubscriptionPlan> {
    vec![&PLAN_FREE, &PLAN_PRO, &PLAN_ENTERPRISE]
}
