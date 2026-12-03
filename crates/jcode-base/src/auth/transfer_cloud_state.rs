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

pub(super) fn identity_hints_match(
    provider: TransferProvider,
    old: &serde_json::Value,
    new: &serde_json::Value,
) -> bool {
    let fields: &[&str] = match provider {
        TransferProvider::OpenAi => &["account_id", "email"],
        TransferProvider::Claude => &["email"],
    };
    let present = |value: &serde_json::Value| value.as_str().is_some_and(|s| !s.trim().is_empty());
    // A hint missing on either side is not evidence of a different account:
    // older refreshes dropped `email` when the grant omitted id_token. Any hint
    // present on both sides must still match exactly, and at least one hint
    // must be shared so an identity-less entry cannot absorb another account.
    let mut shared = false;
    for key in fields {
        let (a, b) = (&old[*key], &new[*key]);
        if present(a) && present(b) {
            if a != b {
                return false;
            }
            shared = true;
        }
    }
    shared || fields.iter().all(|key| old[*key] == new[*key])
}
