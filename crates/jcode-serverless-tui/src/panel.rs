#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Workers,
    Runtime,
}

impl Panel {
    pub const ALL: [Self; 2] = [Self::Workers, Self::Runtime];

    pub fn tabs(self) -> &'static [&'static str] {
        match self {
            Self::Workers => &[
                "Sessions",
                "Clients",
                "Workers",
                "Tenants",
                "Accounts",
                "Environments",
                "History",
                "Errors",
            ],
            Self::Runtime => &[
                "AWS Host",
                "Vault",
                "Auth Proxy",
                "Endpoints",
                "Cost",
                "Onboarding",
            ],
        }
    }
}
