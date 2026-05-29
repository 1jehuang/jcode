use async_trait::async_trait;

pub trait TenantScoped {
    fn org_id(&self) -> &str;
}

#[async_trait]
pub trait AuditLogged {
    type Action;
    async fn record_audit(
        &self,
        action: Self::Action,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
}
