//! Adaptive request-body compression for LLM provider calls.
//!
//! Every turn re-sends the whole conversation, so request bodies routinely
//! reach hundreds of KB. On a slow uplink that upload sits directly on the
//! time-to-first-token path. gzip level 1 compresses session JSON 1.3-3x at
//! roughly 200 MB/s, so compression wins whenever the upload time saved exceeds
//! the encode cost plus the provider's decode cost.
//!
//! Whether it wins depends on the user's network, so the decision is dynamic:
//! large bodies are streamed in chunks and the rate at which hyper pulls them
//! (after the socket buffer fills) gives a passive estimate of upload
//! bandwidth. No probe traffic is ever sent.
//!
//! Local buffer drains are not network acknowledgments. Discard bursts too
//! short to establish backpressure, react immediately to slower transfers,
//! and smooth recovery in seconds per bit so one fast writer cannot erase
//! a congested upload observed by another session.
//!
//! Measured break-even (Anthropic, shaped uplink, gzip-1):
//! - >= 50 Mbit/s: neutral within noise, even at 900 KB.
//! - 10 Mbit/s: +170 ms at 270 KB, +265 ms at 900 KB.
//! - 5 Mbit/s: +145 ms at 68 KB, +630 ms at 270 KB.
//! - Bodies under ~32 KB never benefit measurably.
//!
//! Only endpoints verified to accept `Content-Encoding: gzip` are eligible.
//! OpenAI's public API (`identity|zstd` only), OpenRouter, and the jcode router
//! reject gzip, and custom/proxy base URLs are never assumed to support it.

use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// User-facing compression policy (`[provider] request_compression`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionMode {
    /// Never compress.
    Off,
    /// Compress when the bandwidth model predicts a latency win.
    Auto,
    /// Compress every eligible body at or above the minimum size.
    Always,
}

impl CompressionMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "no" | "0" | "never" | "disabled" => Some(Self::Off),
            "auto" | "" | "adaptive" => Some(Self::Auto),
            "always" | "on" | "true" | "yes" | "1" | "force" => Some(Self::Always),
            _ => None,
        }
    }
}

/// Bodies smaller than this are never compressed: savings are below noise.
pub const MIN_COMPRESS_BYTES: usize = 32 * 1024;
/// With no recent evidence, favor compression for conversation-sized bodies.
const DEFAULT_UPLINK_BPS: f64 = 10e6;
const MIN_SAMPLE_DURATION: Duration = Duration::from_millis(10);
const ESTIMATE_LIFETIME: Duration = Duration::from_secs(300);
/// Combined client encode + provider decode throughput, in bytes per second.
/// flate2 level 1 measured ~200 MB/s on session JSON; halved for decode and
/// slower client CPUs.
const CODEC_BYTES_PER_SEC: f64 = 100e6;
/// Predicted saving required before compressing, to stay out of the noise.
const MIN_SAVING: Duration = Duration::from_millis(15);
/// Bandwidth samples need a body big enough to overflow socket buffering.
const MIN_SAMPLE_BYTES: usize = 192 * 1024;
/// Bytes pulled before the clock starts: these land in the kernel send buffer
/// at memory speed and say nothing about the network.
const SAMPLE_SKIP_BYTES: usize = 96 * 1024;
const SAMPLE_CHUNK_BYTES: usize = 32 * 1024;
const EWMA_ALPHA: f64 = 0.35;

#[derive(Debug, Clone, Copy)]
struct UplinkEstimate {
    bps: f64,
    measured: Instant,
}

static UPLINK: Mutex<Option<UplinkEstimate>> = Mutex::new(None);

/// Current uplink estimate in bits per second, if any sample has been taken.
pub fn uplink_estimate_bps() -> Option<f64> {
    UPLINK
        .lock()
        .ok()?
        .filter(|e| e.measured.elapsed() < ESTIMATE_LIFETIME)
        .map(|e| e.bps)
}

/// HTTP body pulls and WebSocket writes both measure userspace handoff. A
/// near-instant handoff is possible on a saturated socket with buffer space.
fn record_upload(bytes: usize, elapsed: Duration) -> Option<f64> {
    if bytes < SAMPLE_CHUNK_BYTES * 2 || elapsed < MIN_SAMPLE_DURATION {
        return None;
    }
    let bps = (bytes as f64 * 8.0 / elapsed.as_secs_f64()).clamp(1e3, 2e9);
    let mut guard = match UPLINK.lock() {
        Ok(guard) => guard,
        Err(error) => {
            jcode_logging::warn(&format!(
                "request_compression: skipping upload sample after poisoned uplink lock: {error}"
            ));
            return None;
        }
    };
    let estimate = match *guard {
        Some(prev) if prev.measured.elapsed() < ESTIMATE_LIFETIME && prev.bps < bps => {
            1.0 / ((1.0 - EWMA_ALPHA) / prev.bps + EWMA_ALPHA / bps)
        }
        _ => bps,
    };
    *guard = Some(UplinkEstimate {
        bps: estimate,
        measured: Instant::now(),
    });
    Some(estimate)
}

fn reset_uplink_for_tests(value: Option<f64>) {
    if let Ok(mut guard) = UPLINK.lock() {
        *guard = value.map(|bps| UplinkEstimate {
            bps,
            measured: Instant::now(),
        });
    }
}

/// A request-body content coding an endpoint is known to accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyEncoding {
    Gzip,
    Zstd,
}

impl BodyEncoding {
    fn header_value(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
        }
    }
}

/// Highest raw/compressed ratio sent zstd-encoded. api.openai.com rejects
/// bodies past an "expansion limit" (HTTP 413): a live probe accepted 82x and
/// rejected 142x. Real session JSON is 2-4x; anything this extreme is
/// synthetic padding, which is sent raw rather than risk a hard failure.
const MAX_ZSTD_EXPANSION: usize = 50;

/// The content coding an endpoint is verified to accept, if any. Verified live
/// (real request decoded, truncated body rejected):
/// - gzip: api.anthropic.com `/v1/messages` (API key and OAuth), chatgpt.com
///   Codex backend.
/// - zstd: api.openai.com `/v1/responses` (gzip is rejected there).
///
/// OpenRouter, the jcode router, `/v1/chat/completions`, and any custom or
/// proxied base URL are never assumed to support compressed bodies.
pub fn endpoint_encoding(url: &str) -> Option<BodyEncoding> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let path = &rest[host.len()..];
    match host.to_ascii_lowercase().as_str() {
        "api.anthropic.com" if path.starts_with("/v1/messages") => Some(BodyEncoding::Gzip),
        "chatgpt.com" if path.starts_with("/backend-api/codex/") => Some(BodyEncoding::Gzip),
        "api.openai.com" if path.starts_with("/v1/responses") => Some(BodyEncoding::Zstd),
        _ => None,
    }
}

/// Whether an endpoint is known to accept gzip-encoded request bodies.
pub fn endpoint_accepts_gzip(url: &str) -> bool {
    endpoint_encoding(url) == Some(BodyEncoding::Gzip)
}

/// Predicted wall-clock saving from sending `compressed` bytes instead of `raw`
/// bytes over an uplink of `uplink_bps`. Negative means compression loses.
pub fn predicted_saving_secs(raw: usize, compressed: usize, uplink_bps: f64) -> f64 {
    let saved_bits = (raw.saturating_sub(compressed) as f64) * 8.0;
    let upload_saved = saved_bits / uplink_bps.max(1.0);
    let codec_cost = raw as f64 / CODEC_BYTES_PER_SEC;
    upload_saved - codec_cost
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Raw(&'static str),
    Gzip { compressed_len: usize },
    Zstd { compressed_len: usize },
}

/// Decide how to send a body. Compresses lazily: skips encode work entirely
/// when even perfect compression could not pay off.
fn decide(
    raw: &[u8],
    mode: CompressionMode,
    encoding: Option<BodyEncoding>,
    uplink_bps: f64,
) -> (Decision, Option<Vec<u8>>) {
    if mode == CompressionMode::Off {
        return (Decision::Raw("disabled"), None);
    }
    let Some(encoding) = encoding else {
        return (Decision::Raw("endpoint"), None);
    };
    if raw.len() < MIN_COMPRESS_BYTES {
        return (Decision::Raw("small"), None);
    }
    let min_saving = MIN_SAVING.as_secs_f64();
    if mode == CompressionMode::Auto && predicted_saving_secs(raw.len(), 0, uplink_bps) < min_saving
    {
        return (Decision::Raw("fast-uplink"), None);
    }
    let compressed = match encoding {
        BodyEncoding::Gzip => gzip_fast(raw),
        BodyEncoding::Zstd => zstd_fast(raw),
    };
    let Some(mut compressed) = compressed else {
        return (Decision::Raw("encode-error"), None);
    };
    if encoding == BodyEncoding::Zstd && raw.len() > compressed.len() * MAX_ZSTD_EXPANSION {
        return (Decision::Raw("expansion-limit"), None);
    }
    let worth_it = match mode {
        CompressionMode::Always => compressed.len() < raw.len(),
        _ => predicted_saving_secs(raw.len(), compressed.len(), uplink_bps) >= min_saving,
    };
    if !worth_it {
        return (Decision::Raw("low-ratio"), None);
    }
    // Only the selected wire body survives until upload completes. Release
    // raw-size estimates and codec growth slack for both encodings, but avoid
    // a realloc/copy for bodies rejected by ratio or expansion-limit checks.
    compressed.shrink_to_fit();
    let compressed_len = compressed.len();
    let decision = match encoding {
        BodyEncoding::Gzip => Decision::Gzip { compressed_len },
        BodyEncoding::Zstd => Decision::Zstd { compressed_len },
    };
    (decision, Some(compressed))
}

fn zstd_fast(raw: &[u8]) -> Option<Vec<u8>> {
    // Level 1 is zstd's fastest standard level and still beats gzip-1's ratio.
    zstd::bulk::compress(raw, 1).ok()
}

fn gzip_fast(raw: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::with_capacity(raw.len() / 2),
        flate2::Compression::fast(),
    );
    encoder.write_all(raw).ok()?;
    encoder.finish().ok()
}

/// Conservative compression ratio assumed when a decision must be made before
/// compressing (streaming transports with a shared deflate context cannot
/// compress speculatively and then discard). Measured session JSON ranges
/// 1.3-3.6x at gzip-1.
const ASSUMED_STREAM_RATIO: f64 = 1.5;

/// Whether a single outbound message on a compressed stream (WebSocket
/// permessage-deflate) should be compressed. Mirrors [`json_body`]'s policy:
/// never below [`MIN_COMPRESS_BYTES`]; in `Auto`, only when the uplink model
/// predicts a saving at a conservative assumed ratio.
pub fn should_compress_stream_message(raw_len: usize, mode: CompressionMode) -> bool {
    if mode == CompressionMode::Off || raw_len < MIN_COMPRESS_BYTES {
        return false;
    }
    if mode == CompressionMode::Always {
        return true;
    }
    let assumed = (raw_len as f64 / ASSUMED_STREAM_RATIO) as usize;
    let uplink = uplink_estimate_bps().unwrap_or(DEFAULT_UPLINK_BPS);
    predicted_saving_secs(raw_len, assumed, uplink) >= MIN_SAVING.as_secs_f64()
}

/// Feed an externally measured upload (for example a WebSocket writer that
/// timed `bytes` draining over `elapsed`) into the shared uplink estimate.
pub fn record_external_uplink_sample(bytes: usize, elapsed: Duration) {
    record_upload(bytes, elapsed);
}

/// Bytes a stream writer should skip before timing an upload sample: these
/// land in the kernel send buffer at memory speed.
pub const STREAM_SAMPLE_SKIP_BYTES: usize = SAMPLE_SKIP_BYTES;
/// Minimum wire size of a message worth timing for uplink bandwidth.
pub const STREAM_MIN_SAMPLE_BYTES: usize = MIN_SAMPLE_BYTES;

/// Test hook for downstream crates: pin the uplink estimate.
#[doc(hidden)]
pub fn set_uplink_estimate_for_tests(value: Option<f64>) {
    reset_uplink_for_tests(value);
}

/// Attach `body` as JSON to `builder`, gzip-compressing it when the endpoint
/// supports it and the uplink model predicts a latency win. Large bodies are
/// streamed so their upload rate refines the model for future turns.
pub fn json_body<T: serde::Serialize + ?Sized>(
    builder: reqwest::RequestBuilder,
    url: &str,
    body: &T,
    mode: CompressionMode,
) -> anyhow::Result<reqwest::RequestBuilder> {
    let raw = serde_json::to_vec(body)?;
    let encoding = endpoint_encoding(url);
    let eligible = encoding.is_some();
    let uplink = uplink_estimate_bps();
    let started = Instant::now();
    let (decision, compressed) = decide(&raw, mode, encoding, uplink.unwrap_or(DEFAULT_UPLINK_BPS));
    let builder = builder.header(reqwest::header::CONTENT_TYPE, "application/json");
    let raw_len = raw.len();
    let (builder, wire) = match (compressed, encoding) {
        (Some(bytes), Some(encoding)) => {
            // Compression decisions are final. The raw allocation is no longer
            // needed while handing off the wire body.
            drop(raw);
            (
                builder.header(reqwest::header::CONTENT_ENCODING, encoding.header_value()),
                bytes,
            )
        }
        _ => (builder, raw),
    };
    if raw_len >= MIN_COMPRESS_BYTES {
        jcode_logging::info(&format!(
            "request_compression: decision={:?} raw={}B wire={}B uplink_est={} encode={}ms",
            decision,
            raw_len,
            wire.len(),
            uplink
                .map(|bps| format!("{:.1}Mbit", bps / 1e6))
                .unwrap_or_else(|| "unknown".to_string()),
            started.elapsed().as_millis()
        ));
    }
    // Only sample on eligible endpoints: bandwidth estimates are useless
    // elsewhere, and keeping other requests on a plain body avoids any
    // streaming-body quirks with third-party proxies.
    if eligible && mode != CompressionMode::Off && wire.len() >= MIN_SAMPLE_BYTES {
        Ok(sampling_body(builder, wire))
    } else {
        Ok(builder.body(wire))
    }
}

/// Stream `wire` in fixed chunks, timing how fast hyper pulls them. Once the
/// send buffer is full, hyper can only pull as fast as TCP drains, so the pull
/// rate tracks real uplink throughput.
fn sampling_body(builder: reqwest::RequestBuilder, wire: Vec<u8>) -> reqwest::RequestBuilder {
    let total = wire.len();
    let wire = bytes::Bytes::from(wire);
    let mut sampler = UploadSampler::new(total);
    let chunks = (0..total).step_by(SAMPLE_CHUNK_BYTES).map(move |start| {
        let end = (start + SAMPLE_CHUNK_BYTES).min(total);
        sampler.on_pull(start, end);
        Ok::<_, std::io::Error>(wire.slice(start..end))
    });
    builder
        .header(reqwest::header::CONTENT_LENGTH, total)
        .body(reqwest::Body::wrap_stream(futures::stream::iter(chunks)))
}

struct UploadSampler {
    total: usize,
    clock_start: Option<(usize, Instant)>,
}

impl UploadSampler {
    fn new(total: usize) -> Self {
        Self {
            total,
            clock_start: None,
        }
    }

    /// Called as each chunk `[start, end)` is handed to hyper. Hyper pulls a
    /// chunk only after the previous one was written into the socket, so the
    /// pull of the final chunk marks when all earlier bytes left userspace.
    fn on_pull(&mut self, start: usize, end: usize) {
        let now = Instant::now();
        if self.clock_start.is_none() && start >= SAMPLE_SKIP_BYTES {
            self.clock_start = Some((start, now));
        }
        if end == self.total
            && let Some((from, at)) = self.clock_start
        {
            let elapsed = now.duration_since(at);
            let bytes = start.saturating_sub(from);
            if let Some(estimate) = record_upload(bytes, elapsed) {
                jcode_logging::info(&format!(
                    "request_compression: uplink sample {:.2}Mbit ({}B in {}ms), estimate now {:.2}Mbit",
                    bytes as f64 * 8.0 / elapsed.as_secs_f64() / 1e6,
                    bytes,
                    elapsed.as_millis(),
                    estimate / 1e6
                ));
            }
        }
    }
}

#[cfg(test)]
#[path = "request_compression_tests.rs"]
mod tests;
