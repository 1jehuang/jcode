//! User-configured OpenAI-compatible transcription, used instead of Nari when
//! `[dictation].transcription_endpoint` is set (for example a local whisper.cpp
//! or speaches server). Audio is buffered until the recording ends, then
//! uploaded once as a 16 kHz mono PCM16 WAV. Partial transcripts are not
//! streamed. No audio, transcript, URL, credential, or provider body is logged.
use super::{MAX_AUDIO_BYTES, MAX_RECORDING_DURATION, NariEvent, VoiceError};
use serde::Deserialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::mpsc;

const SAMPLE_RATE: u32 = 16_000;

pub(crate) struct LocalTranscriber {
    endpoint: reqwest::Url,
    model: String,
    key: Option<String>,
    prompt: String,
}

impl LocalTranscriber {
    /// `Ok(None)` when no endpoint is configured, so Nari stays the default.
    /// A configured but unusable endpoint or key is an error, never a silent
    /// fallback to Nari.
    pub(crate) fn configured(prompt: &str) -> Result<Option<Self>, VoiceError> {
        let cfg = jcode_base::config::config().dictation.clone();
        let Some(endpoint) = cfg.transcription_endpoint else {
            return Ok(None);
        };
        let key = match cfg.transcription_api_key_env.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(name) => Some(
                std::env::var(name)
                    .ok()
                    .filter(|key| !key.trim().is_empty())
                    .ok_or(VoiceError::TranscriptionEndpointInvalid)?,
            ),
        };
        let model = match cfg.transcription_model.trim() {
            "" => "whisper-1".to_string(),
            model => model.to_string(),
        };
        Self::new(&endpoint, model, key, prompt).map(Some)
    }

    pub(crate) fn new(
        endpoint: &str,
        model: String,
        key: Option<String>,
        prompt: &str,
    ) -> Result<Self, VoiceError> {
        let endpoint = validate_endpoint(endpoint)?;
        Ok(Self {
            endpoint,
            model,
            key,
            prompt: prompt.to_string(),
        })
    }

    /// Same contract as the Nari stream: drain PCM until every sender drops,
    /// then return the final transcript. Emits one `Transcript` on success.
    pub(crate) async fn run(
        &self,
        mut pcm: mpsc::Receiver<Vec<i16>>,
        event: &mut impl FnMut(NariEvent),
        cancel: &Arc<AtomicBool>,
    ) -> Result<String, VoiceError> {
        let max_samples = (SAMPLE_RATE as usize * MAX_RECORDING_DURATION.as_secs() as usize)
            .min((MAX_AUDIO_BYTES - 44) / 2);
        let mut samples: Vec<i16> = Vec::new();
        while let Some(chunk) = pcm.recv().await {
            if cancel.load(Ordering::SeqCst) {
                return Err(VoiceError::Cancelled);
            }
            if chunk.is_empty() || chunk.len() > super::NARI_PCM_CHUNK_SAMPLES {
                return Err(VoiceError::InvalidAudio);
            }
            if samples.len() + chunk.len() > max_samples {
                return Err(VoiceError::InvalidAudio);
            }
            samples.extend_from_slice(&chunk);
        }
        if samples.is_empty() {
            return Ok(String::new());
        }
        let text = self.transcribe(&wav(&samples)).await?;
        if !text.is_empty() {
            event(NariEvent::Transcript(text.clone()));
        }
        Ok(text)
    }

    async fn transcribe(&self, wav: &[u8]) -> Result<String, VoiceError> {
        let mut form = reqwest::multipart::Form::new()
            .part(
                "file",
                reqwest::multipart::Part::bytes(wav.to_vec())
                    .file_name("recording.wav")
                    .mime_str("audio/wav")
                    .map_err(|_| VoiceError::InvalidAudio)?,
            )
            .text("model", self.model.clone())
            .text("response_format", "json");
        if !self.prompt.is_empty() {
            form = form.text("prompt", self.prompt.clone());
        }
        let mut request = super::client()?
            .post(self.endpoint.clone())
            .multipart(form)
            .timeout(super::TRANSCRIPTION_TIMEOUT);
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(super::network_error)?;
        #[derive(Deserialize)]
        struct Transcript {
            text: String,
        }
        let transcript: Transcript =
            serde_json::from_slice(&super::response_bytes(response).await?)
                .map_err(|_| VoiceError::InvalidResponse)?;
        Ok(super::nari::correct_transcript(transcript.text.trim()))
    }
}

/// HTTPS anywhere, plain HTTP only to loopback, so a bearer key never crosses
/// the network in clear text. No credentials or fragment in the URL.
fn validate_endpoint(raw: &str) -> Result<reqwest::Url, VoiceError> {
    let url =
        reqwest::Url::parse(raw.trim()).map_err(|_| VoiceError::TranscriptionEndpointInvalid)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(VoiceError::TranscriptionEndpointInvalid);
    }
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(&url) => {}
        _ => return Err(VoiceError::TranscriptionEndpointInvalid),
    }
    Ok(url)
}

fn is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[cfg(test)]
#[path = "local_stt_tests.rs"]
mod tests;
