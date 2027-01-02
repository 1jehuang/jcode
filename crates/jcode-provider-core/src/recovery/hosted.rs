//! Display-only causes for hosted turns. A receipt describes whether an
//! attempt can be repeated, not why it stopped. Never use these labels to
//! authorize another request. Only fixed text crosses into mobile history.
use super::{
    HOSTED_ACCOUNT_COOLDOWN, HOSTED_LOGIN_REJECTED, HOSTED_POOL_UNAVAILABLE, PreviewUnavailable,
};
use reqwest::StatusCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostedCause {
    Video(PreviewUnavailable),
    #[serde(rename = "video_decode")]
    VideoLegacy,
    VideoMetadata,
    VideoWorker,
    VideoUpgrade,
    Quota,
    Cooldown,
    Pool,
    Login,
    ApiKey,
    Permission,
    Balance,
    RateLimit,
    ModelConnection,
    ProviderConnection,
    ModelUnavailable,
    InputSize,
    UnsupportedMedia,
    UnsupportedTools,
    ProviderUnavailable(u16),
    ProviderRequest(u16),
    LocalEndpoint,
    MissingModel,
    EndpointNotFound,
    Screening,
    ServiceDegraded,
    BedrockLogin,
    OrganizationPolicy,
    WrongCredential,
    SessionLogin,
    NotSent,
    UploadTimeout,
}

impl HostedCause {
    pub fn summary(self) -> String {
        use HostedCause::*;
        match self {
            Video(PreviewUnavailable::Decode) | VideoLegacy => {
                "The computer couldn't decode the video."
            }
            Video(PreviewUnavailable::Dependency) => {
                "The computer couldn't start a compatible video decoder."
            }
            Video(PreviewUnavailable::Timeout) => "Video decoding timed out on the computer.",
            Video(PreviewUnavailable::Storage) => {
                "The computer couldn't prepare temporary video storage."
            }
            Video(PreviewUnavailable::NoTrack) => "The file has no video track.",
            Video(PreviewUnavailable::NoFrames) => "The video preview contained no frames.",
            Video(PreviewUnavailable::Dimensions) => "The video dimensions aren't supported.",
            Video(PreviewUnavailable::Rotation) => "The video's display rotation isn't supported.",
            VideoMetadata => "The computer couldn't read the video metadata.",
            VideoWorker => "Jcode couldn't read the video on the connected computer.",
            VideoUpgrade => "The connected computer doesn't support hosted video reads.",
            Quota => "The selected account is out of quota.",
            Cooldown => "The selected account is cooling down.",
            Pool => "None of the approved accounts are available.",
            Login => "Jcode couldn't refresh the provider login.",
            ApiKey => "The model provider rejected the API key.",
            Permission => "The model provider denied access.",
            Balance => "The provider declined the request because of a spending or credit limit.",
            RateLimit => "The model provider rate limited this request (HTTP 429).",
            ModelConnection => "Jcode lost contact with the device running the model.",
            ProviderConnection => "The device running the model couldn't reach the provider.",
            ModelUnavailable => "The selected model isn't available for this login.",
            InputSize => "The chat and attachments exceed the model's input limit.",
            UnsupportedMedia => "The selected model can't process this media.",
            UnsupportedTools => "The selected model doesn't support tools.",
            ProviderUnavailable(status) => {
                return format!("The model provider reported a service error (HTTP {status}).");
            }
            ProviderRequest(status) => {
                return format!("The model provider rejected the request (HTTP {status}).");
            }
            LocalEndpoint => "The device running the model couldn't reach its local server.",
            MissingModel => "The selected model is not loaded on the inference server.",
            EndpointNotFound => "The provider couldn't find this endpoint or model (HTTP 404).",
            Screening => {
                "The model provider rejected the input during content safety screening (HTTP 422)."
            }
            ServiceDegraded => "The selected model is temporarily unavailable at the provider.",
            BedrockLogin => "The device running Jcode couldn't find AWS credentials.",
            OrganizationPolicy => "This organization blocks Claude OAuth sign-in.",
            WrongCredential => "A platform API key can't sign in to ChatGPT.",
            SessionLogin => "Jcode couldn't access the logins for this session.",
            NotSent => "Jcode couldn't connect to the hosted runtime. Your message wasn't sent.",
            UploadTimeout => "The upload timed out before work started. Your message wasn't sent.",
        }
        .to_owned()
    }

    pub fn action(self) -> &'static str {
        use HostedCause::*;
        match self {
            VideoLegacy => {
                "Check for FFmpeg 6 or newer on the computer. For a captioned MP4, update Jcode or continue without the video."
            }
            Video(PreviewUnavailable::Dependency) => {
                "Install FFmpeg 6 or newer with ffmpeg and ffprobe on the computer's PATH, or continue without the video."
            }
            Video(PreviewUnavailable::Storage) => {
                "Check free space and temporary file permissions on the computer."
            }
            Video(PreviewUnavailable::Timeout) => {
                "Use a shorter clip or continue without the video."
            }
            Video(PreviewUnavailable::Dimensions) => {
                "Resize the video to at most 4096 pixels per side and 9,437,184 pixels per frame."
            }
            Video(_) | VideoMetadata => {
                "Try an H.264 MP4 without extra tracks, or continue without the video."
            }
            VideoWorker => {
                "Check the file and reconnect the computer, or continue without the video."
            }
            VideoUpgrade => {
                "Update Jcode on the computer and reconnect it, or continue without the video."
            }
            Quota | Pool | Cooldown => {
                "Check /account for limits and reset times, or choose a login with /model."
            }
            Login => "Sign in again with /login or choose another account with /model.",
            ApiKey => "Update the key with /login key or choose a different login with /model.",
            Permission => "Check your provider login and model permissions.",
            Balance => "Check your provider balance and spending limits.",
            RateLimit => "Check the provider's usage limits and reset time.",
            ModelConnection => {
                "Reconnect that device and check /model. If this recurs, update Jcode on that device."
            }
            ProviderConnection => {
                "Check the provider endpoint and network connection on that device."
            }
            ModelUnavailable => {
                "Run /refresh-model-list on the signed-in device, then choose an available model with /model."
            }
            InputSize => {
                "Shorten the chat, remove large attachments, or choose a model with more input capacity using /model."
            }
            UnsupportedMedia => {
                "Use /model to choose a model with media support, or start a text-only chat."
            }
            UnsupportedTools => "Choose a model with tool support using /model.",
            LocalEndpoint => {
                "Check that the local server is running, the model is loaded and the base URL is correct."
            }
            MissingModel => {
                "Load the model on that device, then run /refresh-model-list and select its exact ID with /model."
            }
            EndpointNotFound => {
                "Check the API base URL and version, then run /refresh-model-list and select the model with /model."
            }
            Screening => {
                "Review the message and included context against the provider's policy before sending again."
            }
            ServiceDegraded => "Wait for service to recover or choose another model with /model.",
            BedrockLogin => {
                "Check the AWS profile or renew SSO on that device. For a Bedrock API key, run /login bedrock."
            }
            OrganizationPolicy => {
                "Ask your administrator to allow it, or choose another login with /model."
            }
            WrongCredential => {
                "Use /login to select ChatGPT or explicitly choose the separately billed OpenAI API key option."
            }
            SessionLogin => {
                "Reconnect to refresh this session, or use /login to sign in to Jcode again."
            }
            ProviderUnavailable(_) => {
                "Check the provider's service status or choose another model with /model."
            }
            ProviderRequest(_) => {
                "Check that the selected model accepts this input and its parameters."
            }
            NotSent | UploadTimeout => "Send the message again when you're connected.",
        }
    }
}

/// Only the outer status emitted by the turn client, never an HTTP number
/// quoted in provider prose. The returned number is safe to display alone.
pub fn hosted_turn_status(error: &str) -> Option<u16> {
    turn_response(error).map(|(code, _)| code)
}

fn turn_response(error: &str) -> Option<(u16, &str)> {
    let (status, body) = error.strip_prefix("turn failed (")?.split_once("): ")?;
    let (code, reason) = status.split_once(' ')?;
    let Ok(code) = StatusCode::from_bytes(code.as_bytes()) else {
        return None;
    };
    (code.canonical_reason() == Some(reason) && (code.is_client_error() || code.is_server_error()))
        .then_some((code.as_u16(), body))
}

/// Parse complete gateway diagnostics, not fragments of private tool or
/// provider output. An unknown or cancelled receipt never unwraps as a cause.
pub fn hosted_cause(error: &str) -> Option<HostedCause> {
    use HostedCause::*;
    const WRAPPER: &str = "turn execution or persistence failed: ";
    fn committed(s: &str) -> Option<&str> {
        s.strip_prefix(super::HOSTED_NO_REPLAY)?.strip_prefix(' ')
    }
    if error == super::SERVERLESS_RECONNECT_EXHAUSTED {
        return Some(NotSent);
    }
    if super::serverless_upload_exhausted(error) {
        return Some(UploadTimeout);
    }
    let body = turn_response(error).map_or(error, |(_, body)| body);
    let wrapped = body.strip_prefix(WRAPPER);
    let body = wrapped.unwrap_or(body);
    let mut detail = body;
    if let Some(inner) = committed(body) {
        detail = inner;
        while let Some(inner) = committed(detail) {
            detail = inner;
        }
        // Released gateways insert this review reminder for some worker failures.
        detail = detail
            .strip_prefix(
                "Check the conversation and workspace for completed work before continuing. ",
            )
            .unwrap_or(detail);
    } else if wrapped.is_none() {
        return None;
    }
    if let Some(video) = PreviewUnavailable::from_diagnostic(detail) {
        return Some(Video(video));
    }
    // The worker fallback can include a provider status. Accept exactly the
    // generated sentence, never a status quoted in a nested diagnostic.
    if let Some(status) = detail
        .strip_prefix("The model provider returned HTTP ")
        .and_then(|s| s.strip_suffix(". Check the provider's service status."))
        && let Ok(code) = StatusCode::from_bytes(status.as_bytes())
        && code.is_server_error()
    {
        return Some(ProviderUnavailable(code.as_u16()));
    }
    if let Some(status) = detail
        .strip_prefix("The model provider rejected the request (HTTP ")
        .and_then(|s| {
            s.strip_suffix("). Check that the model accepts the supplied input and parameters.")
        })
        && let Ok(code) = StatusCode::from_bytes(status.as_bytes())
        && code.is_client_error()
    {
        return Some(ProviderRequest(code.as_u16()));
    }
    Some(match detail {
        "The submitting client could not decode this video. Check the file and install FFmpeg 6 or newer on that device." => {
            VideoLegacy
        }
        "Could not read video metadata on the submitting device. Check the file, try an H.264 MP4, or remove the attachment." => {
            VideoMetadata
        }
        "Hosted video requires a compatible submitting worker. Upgrade your Jcode client and reconnect."
        | "Video needs a connected Jcode client with video support. Update the client and reconnect." => {
            VideoUpgrade
        }
        "The submitting client could not read this video. Check the file and reconnect that device."
        | "Reconnect the submitting Jcode client to read video in this session." => VideoWorker,
        "selected serverless account has exhausted its usage quota" => Quota,
        HOSTED_ACCOUNT_COOLDOWN | "selected serverless account is cooling down" => Cooldown,
        HOSTED_POOL_UNAVAILABLE | "no BYOK pool account currently available" => Pool,
        crate::transport::BEDROCK_CREDENTIALS_NOT_LOADED => BedrockLogin,
        "This organization blocks Claude OAuth sign-in. Ask your administrator to allow it, or choose another login with /model." => {
            OrganizationPolicy
        }
        "A platform API key cannot sign in to ChatGPT. Update Jcode and use /login to select ChatGPT or explicitly choose the separately billed OpenAI API key option." => {
            WrongCredential
        }
        "Jcode could not access this session's logins. Reconnect to refresh the session, or use /login to sign in to Jcode again." => {
            SessionLogin
        }
        HOSTED_LOGIN_REJECTED
        | "Gemini rejected this login. Sign in again with /login or choose another login with /model."
        | "GitHub Copilot rejected this login. Sign in again with /login copilot on the device running the model, or choose another login with /model."
        | "Jcode could not refresh the selected serverless login. Check /login or choose another account with /model."
        | "OpenAI refresh token was previously rejected. Sign in again with /login openai, or choose another login with /model."
        | "Claude OAuth refresh token was previously rejected by Anthropic. Sign in again with /login claude, or choose another login with /model." => {
            Login
        }
        "The model provider rejected your API key. Update the key for that provider with /login key or select a different login with /model." => {
            ApiKey
        }
        "The model provider denied this request. Check your provider login and model permissions." => {
            Permission
        }
        "The model provider declined the request. Check your provider balance and spending limits." => {
            Balance
        }
        "The model provider rate limited the request (HTTP 429). Check the provider's usage limits and reset time." => {
            RateLimit
        }
        "This turn lost access to the model on your device. Check the conversation and workspace for completed work before continuing. Reconnect that device and check /model. If this recurs, update Jcode on that device."
        | "The connection to the device running this model is no longer active. Reconnect that device and check /model. If this recurs, update Jcode on that device." => {
            ModelConnection
        }
        "The device running the model could not send the request. Check the provider endpoint and network connection on that device." => {
            ProviderConnection
        }
        "The device running the model could not reach its local endpoint. Check that the local server is running, the model is loaded and the base URL is correct." => {
            LocalEndpoint
        }
        "No model is loaded at this endpoint. Load a model on the inference server, then run /refresh-model-list and select its exact ID with /model."
        | "Ollama could not find this model. Check `ollama list` on the device running Ollama or install the model with `ollama pull`. Run /refresh-model-list and choose the exact installed tag with /model." => {
            MissingModel
        }
        "The model provider could not find the endpoint or model (HTTP 404). Check the API base URL and version (usually /v1) on the device running the model. Run /refresh-model-list and select the exact model ID with /model." => {
            EndpointNotFound
        }
        "The model provider rejected the input during content safety screening (HTTP 422). Review the message and included context against the provider's policy before sending again." => {
            Screening
        }
        "The selected model is temporarily unavailable at the provider. Wait for service to recover or choose an available model with /model." => {
            ServiceDegraded
        }
        "This model is not available through Jcode's GitHub Copilot integration. Run /refresh-model-list and choose an available Copilot model with /model."
        | "GitHub Copilot retired this model. Run /refresh-model-list and choose an available Copilot model with /model. Update Jcode if it keeps selecting the retired default."
        | "The model does not exist or this login cannot use it. Run /refresh-model-list and choose an available model with /model."
        | "This model isn't available on your ChatGPT account. Run /refresh-model-list on the signed-in device, then use /model to choose a model listed for that login." => {
            ModelUnavailable
        }
        "The request is too large for this model. Try a shorter chat, remove large attachments, or select a model with more input capacity using /model." => {
            InputSize
        }
        "This model endpoint cannot process images or other media in the chat. Choose a multimodal model with /model or start a text-only chat without attachments."
        | "This model cannot accept images. Start a chat without image attachments or choose an image-capable model with /model." => {
            UnsupportedMedia
        }
        "The selected model does not support tool calls. Choose a chat model with tool support using /model." => {
            UnsupportedTools
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use HostedCause::*;

    const FAILED: &str = "turn failed (502 Bad Gateway): turn execution or persistence failed: ";
    const STOP: &str = "hosted turn not replayable: ";

    #[test]
    fn hosted_cause_is_independent_of_replay_and_http_status() {
        let decoder = PreviewUnavailable::Dependency;
        for (reason, cause) in [
            (decoder.diagnostic(), Video(decoder)),
            (HOSTED_LOGIN_REJECTED, Login),
            (HOSTED_ACCOUNT_COOLDOWN, Cooldown),
            (HOSTED_POOL_UNAVAILABLE, Pool),
            (
                "The model provider returned HTTP 503. Check the provider's service status.",
                ProviderUnavailable(503),
            ),
            (
                "The model provider rejected the request (HTTP 422). Check that the model accepts the supplied input and parameters.",
                ProviderRequest(422),
            ),
        ] {
            for prefix in [
                "",
                STOP,
                "hosted turn not replayable: hosted turn not replayable: ",
            ] {
                let error = format!("{FAILED}{prefix}{reason}");
                assert_eq!(hosted_turn_status(&error), Some(502));
                assert_eq!(hosted_cause(&error), Some(cause));
                assert_eq!(hosted_cause(&format!("{error} PRIVATE")), None);
                assert_eq!(hosted_cause(&format!("user quoted: {error}")), None);
            }
        }
        assert!(ProviderUnavailable(503).summary().contains("HTTP 503"));
    }

    #[test]
    fn hosted_cause_never_searches_untrusted_output_or_weaker_nested_receipts() {
        for prefix in [
            "tool outcome unknown: ",
            "hosted turn explicitly cancelled: ",
            "PRIVATE ",
        ] {
            let error = format!("{FAILED}{STOP}{prefix}{STOP}{HOSTED_LOGIN_REJECTED}");
            assert!(hosted_cause(&error).is_none());
        }
        for status in [
            "200 OK",
            "502 PRIVATE",
            "502",
            "429 Too Many Requests: PRIVATE",
        ] {
            let error = format!("turn failed ({status}): {STOP}{HOSTED_LOGIN_REJECTED}");
            assert!(hosted_turn_status(&error).is_none());
            assert!(hosted_cause(&error).is_none());
        }
        assert!(hosted_cause(&format!("{FAILED}{STOP}PRIVATE usage_limit_reached")).is_none());
        assert!(
            hosted_cause(&format!(
                "{FAILED}The model provider returned HTTP 401. Check the provider's service status."
            ))
            .is_none()
        );
    }
}
