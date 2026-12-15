pub use jcode_provider_openai::{
    OPENAI_ENCRYPTED_CONTENT_SAFE_MAX_CHARS, build_tools, insert_additional_tools,
    is_openai_encrypted_content_too_large_error, openai_encrypted_content_fallback_summary,
    openai_encrypted_content_is_sendable,
};

use crate::message::Message as ChatMessage;
use jcode_provider_openai::OpenAiRequestLogLevel;
use serde_json::Value;

pub fn build_responses_input(messages: &[ChatMessage]) -> Vec<Value> {
    build_responses_input_for_route(messages, false, false)
}

pub fn build_responses_input_for_route(
    messages: &[ChatMessage],
    persistent: bool,
    video: bool,
) -> Vec<Value> {
    jcode_provider_openai::request::build_responses_input_with_media(
        messages,
        persistent,
        video,
        |level, message| match level {
            OpenAiRequestLogLevel::Info => crate::logging::info(message),
            OpenAiRequestLogLevel::Warn => crate::logging::warn(message),
        },
    )
}
