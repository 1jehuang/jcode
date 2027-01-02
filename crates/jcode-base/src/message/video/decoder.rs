//! Client-side video understanding. Only decoded, requested media crosses the
//! API boundary. Error messages are also sent to the model: never propagate
//! local paths, ffmpeg diagnostics, or deserialization errors here.

mod media;
mod process;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::Semaphore;

use super::PreviewUnavailable;
use process::Input;

const MAX_FRAMES: usize = 128;
const MAX_SECONDS: f64 = 120.0;
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u32 = 4096 * 2304;
const INVALID: &str = "Invalid video read parameters.";
const UNREADABLE: PreviewUnavailable = PreviewUnavailable::Decode;
const TOO_LARGE: &str =
    "Video read too large. Request a shorter interval, fewer frames, or smaller dimensions.";
const TIMEOUT: PreviewUnavailable = PreviewUnavailable::Timeout;

// Bound aggregate decoder memory and CPU across concurrent requests. Each
// permit covers at most one child at a time.
static DECODERS: Semaphore = Semaphore::const_new(4);

pub(super) fn dependency_error(err: &anyhow::Error) -> bool {
    err.downcast_ref::<PreviewUnavailable>() == Some(&PreviewUnavailable::Dependency)
}

// This is a local-client decoder, not an OS sandbox for a multi-tenant host.
async fn decode<T>(
    bytes: &[u8],
    operation: impl AsyncFnOnce(&Input, &Source) -> Result<T>,
) -> Result<T> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= super::MAX_BYTES,
        "Expected a nonempty video up to 16 MiB."
    );
    tokio::time::timeout(Duration::from_secs(30), async {
        let _permit = DECODERS
            .acquire()
            .await
            .context("Video decoder is unavailable.")?;
        let input = Input::new(bytes).await?;
        let source = Source::probe(&input).await?;
        operation(&input, &source).await
    })
    .await
    .map_err(|_| anyhow::anyhow!(TIMEOUT))?
}

pub(super) async fn preview(bytes: &[u8]) -> Result<Vec<(f64, String)>> {
    decode(bytes, media::preview).await
}

pub(super) async fn read(bytes: &[u8], call: &Value) -> Result<Value> {
    let segment = Segment::parse(call)?;
    decode(bytes, async move |input, source| match segment {
        Some(segment) => media::sample(input, source, segment).await,
        None => Ok(json!({
            "duration_seconds": source.duration,
            "width": source.size.width,
            "height": source.size.height,
            "source_fps": source.fps,
            "has_audio": source.audio.is_some(),
        })),
    })
    .await
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Size {
    width: u32,
    height: u32,
}

impl Size {
    fn validate(self) -> Result<Self> {
        ensure!(
            (1..=MAX_SIDE).contains(&self.width)
                && (1..=MAX_SIDE).contains(&self.height)
                && self.width * self.height <= MAX_PIXELS,
            PreviewUnavailable::Dimensions
        );
        Ok(self)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Crop {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frames {
    fps: f64,
    crop: Option<Crop>,
    size: Option<Size>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Modality {
    Frames,
    Audio,
}

#[derive(Deserialize)]
struct Segment {
    start_seconds: f64,
    end_seconds: f64,
    modalities: Vec<Modality>,
    frames: Option<Frames>,
    compression: Option<f64>,
}

impl Segment {
    fn parse(call: &Value) -> Result<Option<Self>> {
        const IDS: [&str; 3] = ["id", "call_id", "video_id"];
        ensure!(
            call["execution"] == "client"
                && IDS.iter().all(|k| {
                    call[*k]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256)
                })
                && call["file_id"].is_null(),
            INVALID
        );
        if call["type"] == "video_metadata_call" {
            // Unlike a read, a metadata call has no status or interval.
            ensure!(call.as_object().is_some_and(|o| o.len() == 5), INVALID);
            return Ok(None);
        }
        ensure!(
            call["type"] == "video_read_call"
                && call["status"] == "completed"
                && call["modalities"]
                    .as_array()
                    .is_some_and(|m| (1..=2).contains(&m.len()) && m.iter().all(Value::is_string)),
            INVALID
        );
        // Derived Deserialize also accepts structs in positional array form.
        // The API only permits named fields in these objects.
        let frames = &call["frames"];
        ensure!(
            [frames, &frames["crop"], &frames["size"]]
                .iter()
                .all(|v| v.is_null() || v.is_object()),
            INVALID
        );
        let segment = Self::deserialize(call).map_err(|_| anyhow::anyhow!(INVALID))?;
        let frames = segment.modalities.contains(&Modality::Frames);
        let audio = segment.modalities.contains(&Modality::Audio);
        ensure!(
            frames == segment.frames.is_some()
                && segment.modalities.len() == usize::from(frames) + usize::from(audio),
            INVALID
        );
        ensure!(
            segment.start_seconds >= 0.0
                && segment.start_seconds < segment.end_seconds
                && segment.end_seconds.is_finite(),
            "Choose a nonempty interval inside the video."
        );
        // Compression is a replay hint for the model, not a JPEG quality knob.
        ensure!(segment.compression.is_none_or(f64::is_finite), INVALID);
        if let Some(options) = &segment.frames {
            ensure!(
                options.fps > 0.0 && options.fps <= 60.0,
                "Request a positive frame rate up to 60 fps."
            );
            if let Some(size) = options.size {
                size.validate()?;
            }
        }
        Ok(Some(segment))
    }
}

struct Source {
    duration: f64,
    size: Size,
    fps: f64,
    video: u32,
    audio: Option<u32>,
}

impl Source {
    async fn probe(input: &Input) -> Result<Self> {
        let mut probe = input.command(process::Tool::Probe).await?;
        probe.args([
            "-show_entries",
            "stream=index,codec_type,width,height,sample_aspect_ratio,avg_frame_rate,r_frame_rate,duration:stream_side_data=rotation:stream_disposition=attached_pic,default:format=duration",
            "-of", "json", "-i", "fd:",
        ]);
        let (data, _) = process::run(probe, 64 * 1024).await?;
        let metadata: Value =
            serde_json::from_slice(&data).map_err(|_| anyhow::anyhow!(UNREADABLE))?;
        Self::from_probe(&metadata)
    }

    fn from_probe(metadata: &Value) -> Result<Self> {
        let streams = metadata["streams"].as_array().context(UNREADABLE)?;
        let track = |kind: &str| {
            streams
                .iter()
                .filter(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"] != 1)
                .min_by_key(|s| s["disposition"]["default"] != 1)
        };
        let video = track("video").context(PreviewUnavailable::NoTrack)?;
        // Containers without a duration can still report it on the stream.
        let duration = |v: &Value| -> Result<f64> {
            let d = v
                .as_str()
                .context(UNREADABLE)?
                .parse::<f64>()
                .context(UNREADABLE)?;
            ensure!(d > 0.0 && d <= 86_400.0, UNREADABLE);
            Ok(d)
        };
        let duration =
            duration(&metadata["format"]["duration"]).or_else(|_| duration(&video["duration"]))?;
        let fps = ratio(&video["avg_frame_rate"], '/')
            .or_else(|| ratio(&video["r_frame_rate"], '/'))
            .context(UNREADABLE)?;
        let number = |v: &Value| u32::try_from(v.as_u64().context(UNREADABLE)?).context(UNREADABLE);
        let mut size = Size {
            width: number(&video["width"])?,
            height: number(&video["height"])?,
        }
        .validate()?;
        // The model crops in display pixels. FFmpeg autorotates before our
        // filter graph, which also normalizes non-square source pixels.
        let aspect = ratio(&video["sample_aspect_ratio"], ':').unwrap_or(1.0);
        size.width = (f64::from(size.width) * aspect).round() as u32;
        let rotation = video["side_data_list"]
            .as_array()
            .and_then(|a| a.iter().find_map(|v| v["rotation"].as_i64()))
            .unwrap_or(0);
        ensure!(rotation % 90 == 0, PreviewUnavailable::Rotation);
        if rotation % 180 != 0 {
            std::mem::swap(&mut size.width, &mut size.height);
        }
        Ok(Self {
            duration,
            size: size.validate()?,
            fps,
            video: number(&video["index"])?,
            audio: track("audio").map(|a| number(&a["index"])).transpose()?,
        })
    }
}

fn ratio(value: &Value, separator: char) -> Option<f64> {
    let (a, b) = value.as_str()?.split_once(separator)?;
    // ffprobe uses N/A and 0/0 for unspecified ratios. Fall back to the
    // alternate frame rate or square pixels only when this ratio is unusable.
    let (Ok(a), Ok(b)) = (a.parse::<f64>(), b.parse::<f64>()) else {
        return None;
    };
    let ratio = a / b;
    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
}
