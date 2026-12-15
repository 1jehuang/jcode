//! Typed pre-acceptance failures guide transport and tenant fallback.

#[derive(Debug)]
pub(super) enum OpenAIStreamFailure {
    OpaqueWsRejection,
    FallbackToHttps(anyhow::Error),
    /// A tenant ChatGPT plan rejected the model before accepting the request.
    /// SSE errors, even those quoting the same message, never set this.
    TenantPlanRejected(anyhow::Error),
    Other(anyhow::Error),
}

impl OpenAIStreamFailure {
    pub(super) fn detail(&self) -> String {
        match self {
            Self::Other(error) | Self::TenantPlanRejected(error) | Self::FallbackToHttps(error) => {
                format!("{error:#}")
            }
            Self::OpaqueWsRejection => "invalid_request_error: Invalid request".into(),
        }
    }

    pub(super) fn into_error(self) -> anyhow::Error {
        match self {
            Self::Other(error) | Self::TenantPlanRejected(error) | Self::FallbackToHttps(error) => {
                error
            }
            Self::OpaqueWsRejection => anyhow::anyhow!("invalid_request_error: Invalid request"),
        }
    }
}

impl From<anyhow::Error> for OpenAIStreamFailure {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(err)
    }
}
