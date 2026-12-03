use super::*;

pub(super) fn identity_hints_present(
    provider: TransferProvider,
    account: &serde_json::Value,
) -> bool {
    let fields: &[&str] = match provider {
        TransferProvider::OpenAi => &["account_id", "email"],
        TransferProvider::Claude => &["email"],
    };
    fields
        .iter()
        .any(|key| account[*key].as_str().is_some_and(|s| !s.trim().is_empty()))
}

pub(super) fn cloud_expiry(provider: TransferProvider, account: &serde_json::Value) -> Option<i64> {
    match provider {
        TransferProvider::Claude => account["expires"].as_i64(),
        TransferProvider::OpenAi => account["expires_at"].as_i64().or_else(|| {
            account["access_token"]
                .as_str()
                .and_then(crate::auth::codex::expires_at_from_access_token)
        }),
    }
}
