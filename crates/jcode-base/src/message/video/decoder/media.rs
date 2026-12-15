use super::{
    Frames, Input, MAX_FRAMES, MAX_SECONDS, Modality, Segment, Size, Source, TOO_LARGE, UNREADABLE,
    process,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

const MAX_ENCODED: usize = 10 * 1024 * 1024;
const JPEG: &str = "data:image/jpeg;base64,";
const WAV: &str = "data:audio/wav;base64,";
const RATE: u32 = 24_000;
const NO_FRAMES: &str = "No frame in this interval. Try a wider interval.";

pub(super) async fn sample(input: &Input, source: &Source, segment: Segment) -> Result<Value> {
    let start = segment.start_seconds;
    let end = segment.end_seconds.min(source.duration);
    ensure!(start < end, "Choose an interval inside the video.");
    ensure!(end - start <= MAX_SECONDS, TOO_LARGE);
    let mut output = json!({});
    let mut remaining = MAX_ENCODED;
    if let Some(options) = segment.frames {
        let count = ((end - start) * options.fps).ceil() as usize;
        ensure!((1..=MAX_FRAMES).contains(&count), TOO_LARGE);
        let plan = FramePlan::new(source, options)?;
        let frames = plan
            .extract(input, start, end, count, &mut remaining)
            .await?;
        ensure!(!frames.is_empty(), NO_FRAMES);
        output["frames"] = Value::Array(frames.into_iter().map(|(ts, data)| {
            json!({"timestamp_seconds": ts, "image_url": format!("{JPEG}{data}")})
        }).collect());
    }
    if let Some(index) = source.audio
        && segment.modalities.contains(&Modality::Audio)
    {
        let url = audio(input, index, start, end - start, remaining).await?;
        output["audio"] = json!({"start_seconds": start, "audio_url": url});
    }
    ensure!(output != json!({}), "This video has no audio track.");
    Ok(output)
}

/// Local fallback for routes without native reads. Return raw JPEG base64, not
/// URLs. Seek to independent windows for long videos rather than scanning them.
pub(super) async fn preview(input: &Input, source: &Source) -> Result<Vec<(f64, String)>> {
    const COUNT: usize = 12;
    let Size { width, height } = source.size;
    let scale = (768.0 / f64::from(width.max(height))).min(1.0);
    let resize = |v| (f64::from(v) * scale).round().max(1.0) as u32;
    let size = Size {
        width: resize(width),
        height: resize(height),
    };
    let interval = source.duration / COUNT as f64;
    let plan = FramePlan::new(
        source,
        Frames {
            fps: interval.recip(),
            crop: None,
            size: Some(size),
        },
    )?;
    let mut remaining = MAX_ENCODED;
    let mut frames = Vec::new();
    if interval <= 2.0 {
        frames = plan
            .extract(input, 0.0, source.duration, COUNT, &mut remaining)
            .await?;
    } else {
        for i in 0..COUNT {
            let start = i as f64 * interval;
            let end = (start + 2.0).min(source.duration);
            frames.extend(plan.extract(input, start, end, 1, &mut remaining).await?);
        }
    }
    ensure!(!frames.is_empty(), NO_FRAMES);
    Ok(frames)
}

struct FramePlan {
    index: u32,
    fps: f64,
    filters: String,
}

impl FramePlan {
    fn new(source: &Source, options: Frames) -> Result<Self> {
        let Size { width, height } = source.size;
        let mut filters = format!("scale={width}:{height},setsar=1");
        if let Some(crop) = options.crop {
            let (x, y, w, h) = (crop.x, crop.y, crop.width, crop.height);
            ensure!(
                x < width && y < height && w > 0 && h > 0 && w <= width - x && h <= height - y,
                "Choose a crop inside the video display dimensions."
            );
            filters.push_str(&format!(",crop={w}:{h}:{x}:{y}:exact=1"));
        }
        if let Some(Size { width, height }) = options.size {
            filters.push_str(&format!(",scale={width}:{height},setsar=1"));
        }
        Ok(Self {
            index: source.video,
            fps: options.fps,
            filters,
        })
    }

    async fn extract(
        &self,
        input: &Input,
        start: f64,
        end: f64,
        count: usize,
        remaining: &mut usize,
    ) -> Result<Vec<(f64, String)>> {
        // Select the first *real* frame per requested time bucket. In contrast
        // to the fps filter this neither duplicates frames nor rewrites PTS.
        let bucket = |t| format!("floor(({t}-{start:.9}+0.0000005)*{:.12})", self.fps);
        let filter = format!(
            "settb=AVTB,trim=start={start:.6}:end={end:.6},select='isnan(prev_selected_t)+gt({},{})',{}",
            bucket("t"),
            bucket("prev_selected_t"),
            self.filters
        );
        let mut cmd = input.command(process::Tool::Decode).await?;
        cmd.args([
            "-copyts",
            "-start_at_zero",
            "-ss",
            &format!("{start:.6}"),
            "-t",
            &format!("{:.6}", end - start),
            "-i",
            "fd:",
            "-map",
            &format!("0:{}", self.index),
            "-map_metadata",
            "-1",
            "-vf",
            &filter,
            "-threads",
            "1",
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            "1:1000000",
            "-frames:v",
            &count.to_string(),
            "-c:v",
            "mjpeg",
            "-q:v",
            "4",
            "-stats_mux_pre",
            "pipe:2",
            "-stats_mux_pre_fmt",
            "{pts}:{size}",
            "-protocol_whitelist",
            "pipe",
            "-f",
            "image2pipe",
            "pipe:1",
        ]);
        let (images, stats) = process::run(cmd, *remaining / 4 * 3).await?;
        // With logging disabled stderr contains only one fixed-format record
        // per packet. Validate both streams before returning any image.
        let stats = std::str::from_utf8(&stats).map_err(|_| anyhow::anyhow!(UNREADABLE))?;
        let mut images = images.as_slice();
        let mut frames = Vec::new();
        let mut previous = -1.0;
        for line in stats.lines() {
            let (pts, size) = line.split_once(':').context(UNREADABLE)?;
            let stamp = pts.parse::<u64>().ok().context(UNREADABLE)? as f64 / 1_000_000.0;
            let size = size.parse::<usize>().ok().context(UNREADABLE)?;
            let (jpeg, rest) = images.split_at_checked(size).context(UNREADABLE)?;
            ensure!(
                jpeg.starts_with(&[0xff, 0xd8]) && jpeg.ends_with(&[0xff, 0xd9]),
                UNREADABLE
            );
            images = rest;
            ensure!(stamp > previous && frames.len() < count, UNREADABLE);
            previous = stamp;
            if stamp >= start && stamp < end {
                *remaining = remaining
                    .checked_sub(JPEG.len() + size.div_ceil(3) * 4)
                    .context(TOO_LARGE)?;
                frames.push((stamp, STANDARD.encode(jpeg)));
            }
        }
        ensure!(images.is_empty(), UNREADABLE);
        Ok(frames)
    }
}

async fn audio(
    input: &Input,
    index: u32,
    start: f64,
    duration: f64,
    remaining: usize,
) -> Result<String> {
    ensure!(
        // Subtracting nonzero time offsets can round the exact 12.5 ms
        // minimum a fraction of a microsecond below the threshold.
        duration + 1e-10 >= 0.0125,
        "Request at least 12.5 milliseconds of audio."
    );
    let samples = (duration * f64::from(RATE)).round() as usize;
    let bytes = samples * 2;
    ensure!(
        WAV.len() + (44 + bytes).div_ceil(3) * 4 <= remaining,
        TOO_LARGE
    );
    let mut cmd = input.command(process::Tool::Decode).await?;
    let filter = format!(
        "aresample={RATE}:async=1:first_pts=0,apad=whole_len={samples},atrim=end_sample={samples}"
    );
    cmd.args([
        "-ss",
        &format!("{start:.6}"),
        "-t",
        &format!("{duration:.6}"),
        "-i",
        "fd:",
        "-map",
        &format!("0:{index}"),
        "-threads",
        "1",
        "-af",
        &filter,
        "-ac",
        "1",
        "-ar",
        &RATE.to_string(),
        "-protocol_whitelist",
        "pipe",
        "-f",
        "s16le",
        "pipe:1",
    ]);
    let (pcm, _) = process::run(cmd, bytes).await?;
    ensure!(pcm.len() == bytes, UNREADABLE);
    // WAV muxed to a pipe would leave length fields at 0xffff_ffff. Supply
    // exact RIFF/data lengths for this bounded 24 kHz mono PCM16 recording.
    let mut wav = Vec::with_capacity(44 + bytes);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + bytes as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    wav.extend_from_slice(b"\x02\0\x10\0data");
    wav.extend_from_slice(&(bytes as u32).to_le_bytes());
    wav.extend_from_slice(&pcm);
    let mut url = WAV.to_owned();
    STANDARD.encode_string(wav, &mut url);
    Ok(url)
}
