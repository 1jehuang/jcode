use super::*;

/// Display preview, never a serving receipt or a credential selection input.
#[derive(Debug, PartialEq, Eq)]
pub enum MobileAccountPreview {
    OAuth(Option<String>),
    ApiKey,
}

impl MobileAccountPreview {
    pub fn for_route(
        route: &jcode_provider_core::VaultAccountRoute,
        manifest: &jcode_provider_core::VaultRoutingManifest,
    ) -> Result<Self> {
        if !account_oauth_mode(&route.provider, &route.account_key)? {
            return Ok(Self::ApiKey);
        }
        // A second login can share this mask even if only one currently
        // publishes limits. An ambiguous identity is still an OAuth route.
        let mask = route.masked_email.as_ref().filter(|mask| {
            jcode_provider_core::account_routing::valid_masked_email(mask)
                && manifest
                    .routes
                    .iter()
                    .filter(|other| {
                        other.provider == route.provider && other.masked_email == route.masked_email
                    })
                    .count()
                    == 1
        });
        Ok(Self::OAuth(mask.cloned()))
    }
}

/// Called under the tenant's shared account-health lock. Neither the label
/// nor the selected vault slot crosses this boundary.
pub type MobileOAuth = fn(
    &crate::TenantStore,
    &jcode_provider_core::VaultRoutingManifest,
    &str,
) -> Result<Option<MobileAccountPreview>>;
