use super::*;

pub(super) fn cloud_keys(
    provider: TransferProvider,
) -> (&'static str, &'static str, &'static str, &'static str) {
    match provider {
        TransferProvider::OpenAi => (
            "openai_accounts",
            "active_openai_account",
            "access_token",
            "refresh_token",
        ),
        TransferProvider::Claude => (
            "anthropic_accounts",
            "active_anthropic_account",
            "access",
            "refresh",
        ),
    }
}

pub(super) fn valid_cloud_label(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 256 && !label.chars().any(char::is_control)
}

// Normalize only known account fields, never copy arbitrary store contents.
// Expired access tokens are intentional: the receiving runtime may refresh them.
pub(super) fn cloud_account(
    provider: TransferProvider,
    value: &serde_json::Value,
) -> Result<serde_json::Value, TransferError> {
    let mut value = value.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove("record_id");
    }
    let normalized = match provider {
        TransferProvider::OpenAi => {
            let account: crate::auth::codex::OpenAiAccount =
                serde_json::from_value(value).map_err(|_| TransferError::InvalidPayload)?;
            serde_json::to_value(account)
        }
        TransferProvider::Claude => {
            let account: crate::auth::claude::AnthropicAccount =
                serde_json::from_value(value).map_err(|_| TransferError::InvalidPayload)?;
            serde_json::to_value(account)
        }
    }
    .map_err(|_| TransferError::InvalidPayload)?;
    let (_, _, access, refresh) = cloud_keys(provider);
    if !normalized["label"].as_str().is_some_and(valid_cloud_label)
        || !normalized[access]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        || !normalized[refresh]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(TransferError::InvalidPayload);
    }
    Ok(normalized)
}

pub(super) fn cloud_record_lineage_proven(
    provider: TransferProvider,
    old: &serde_json::Value,
    new: &serde_json::Value,
    baseline: bool,
) -> bool {
    let (_, _, _, refresh) = cloud_keys(provider);
    if baseline || old[refresh] == new[refresh] {
        return true;
    }
    let key = match provider {
        TransferProvider::OpenAi => "account_id",
        TransferProvider::Claude => "email",
    };
    old[key]
        .as_str()
        .is_some_and(|identity| !identity.trim().is_empty() && new[key].as_str() == Some(identity))
}

impl CloudCredentialTransfer {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub fn provider(&self) -> TransferProvider {
        self.provider
    }

    /// Bind an identity-verified cloud return to its source-side display label.
    pub fn with_label(self, label: &str) -> Result<Self, TransferError> {
        if !valid_cloud_label(label) {
            return Err(TransferError::LabelMismatch);
        }
        let mut envelope = parse_cloud(self.provider, &self.label, &self.bytes)?;
        envelope.label = label.into();
        envelope.credential["label"] = label.into();
        let bytes = serde_json::to_vec(&envelope).map_err(|_| TransferError::InvalidPayload)?;
        if bytes.len() > MAX_TRANSFER_BYTES {
            return Err(TransferError::TooLarge);
        }
        Ok(Self {
            bytes,
            label: label.into(),
            provider: self.provider,
        })
    }
}

#[cfg(test)]
mod return_label_tests {
    use super::*;

    fn payload(provider: TransferProvider) -> CloudCredentialTransfer {
        let credential = match provider {
            TransferProvider::Claude => {
                serde_json::json!({"label":"remote-new","access":"dummy-access","refresh":"dummy-refresh","expires":i64::MAX,"scopes":[]})
            }
            TransferProvider::OpenAi => {
                serde_json::json!({"label":"remote-new","access_token":"dummy-access","refresh_token":"dummy-refresh","expires_at":i64::MAX})
            }
        };
        let bytes = serde_json::to_vec(&CloudEnvelope {
            version: 2,
            provider,
            label: "remote-new".into(),
            credential,
        })
        .unwrap();
        CloudCredentialTransfer {
            bytes,
            label: "remote-new".into(),
            provider,
        }
    }

    #[test]
    fn cloud_return_label_preserves_validated_credentials_for_both_providers() {
        for provider in [TransferProvider::Claude, TransferProvider::OpenAi] {
            let old = payload(provider);
            let mut expected = parse_cloud(provider, "remote-new", old.as_bytes())
                .unwrap()
                .credential;
            expected["label"] = "source-old".into();
            let returned = old.with_label("source-old").unwrap();
            assert_eq!(returned.label(), "source-old");
            assert_eq!(
                parse_cloud(provider, "source-old", returned.as_bytes())
                    .unwrap()
                    .credential,
                expected
            );
        }
    }

    #[test]
    fn cloud_return_label_rejects_invalid_labels_and_inconsistent_envelopes() {
        for provider in [TransferProvider::Claude, TransferProvider::OpenAi] {
            for label in ["".to_string(), "bad\nlabel".into(), "x".repeat(257)] {
                assert!(matches!(
                    payload(provider).with_label(&label),
                    Err(TransferError::LabelMismatch)
                ));
            }
            let mut corrupt = payload(provider);
            let mut envelope = parse_cloud(provider, "remote-new", corrupt.as_bytes()).unwrap();
            envelope.credential["label"] = "different-record".into();
            corrupt.bytes = serde_json::to_vec(&envelope).unwrap();
            assert!(matches!(
                corrupt.with_label("source-old"),
                Err(TransferError::LabelMismatch)
            ));
        }
    }
}
