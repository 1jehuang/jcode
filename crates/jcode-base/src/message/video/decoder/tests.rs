use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use process::Tool;

fn metadata_call() -> Value {
    json!({"type":"video_metadata_call", "id":"vmc_1", "call_id":"c1", "execution":"client", "video_id":"v1"})
}

fn read_call() -> Value {
    json!({
        "type":"video_read_call", "id":"vrc_1", "call_id":"c2", "video_id":"v1",
        "execution":"client", "status":"completed", "start_seconds":1, "end_seconds":3,
        "modalities":["frames", "audio"], "compression":0.05,
        "frames":{"fps":2,"size":{"width":48,"height":36},"crop":{"x":96,"y":0,"width":96,"height":108}}
    })
}

#[test]
fn strict_calls_and_frame_options() {
    let mut metadata = metadata_call();
    assert!(Segment::parse(&metadata).unwrap().is_none());
    metadata["status"] = json!("completed");
    assert!(Segment::parse(&metadata).is_err());
    assert!(Segment::parse(&read_call()).unwrap().is_some());
    for (pointer, value) in [
        ("/start_seconds", json!(-1)),
        ("/end_seconds", json!(1)),
        ("/end_seconds", json!("2")),
        ("/execution", json!("server")),
        ("/status", json!("in_progress")),
        ("/call_id", json!(null)),
        ("/compression", json!(false)),
        ("/modalities", json!(["frames", "frames"])),
        ("/modalities", json!(["audio"])),
        ("/modalities", json!(["url"])),
        ("/frames", Value::Null),
        ("/frames", json!([2, null, null])),
        ("/frames/crop", json!([0, 0, 4, 4])),
        ("/frames/size", json!([10, 20])),
        ("/frames/fps", json!(0)),
        ("/frames/fps", json!(61)),
        ("/frames/fps", json!("2,scale=1:1")),
        ("/frames/crop/x", json!(-1)),
        ("/frames/crop/y", json!(1.5)),
        ("/frames/size/width", json!(4097)),
        ("/frames/size/height", json!(0)),
        (
            "/frames/size",
            json!({"width":1,"height":1,"filter":"ignored"}),
        ),
    ] {
        let mut call = read_call();
        *call.pointer_mut(pointer).unwrap() = value;
        assert!(Segment::parse(&call).is_err(), "{pointer}: {call}");
    }
}

#[test]
fn probe_ignores_cover_art_and_returns_display_pixels() {
    let source = Source::from_probe(&json!({
        "format":{"duration":"4.250000"},
        "streams":[
            {"index":0,"codec_type":"video","disposition":{"attached_pic":1}},
            {"index":1,"codec_type":"audio"},
            {"index":2,"codec_type":"video","width":160,"height":90,"sample_aspect_ratio":"3:2",
             "avg_frame_rate":"0/0","r_frame_rate":"25/1","side_data_list":[{"rotation":-90}]},
            {"index":3,"codec_type":"audio","disposition":{"default":1}}
        ]
    }))
    .unwrap();
    assert_eq!((source.video, source.audio), (2, Some(3)));
    assert_eq!((source.size.width, source.size.height), (90, 240));
    assert_eq!((source.duration, source.fps), (4.25, 25.0));
}

#[tokio::test]
async fn empty_and_oversized_input_rejected_before_launch() {
    for video in [&[][..], &vec![0; super::super::MAX_BYTES + 1]] {
        let err = preview(video).await.unwrap_err();
        assert!(!dependency_error(&err));
        assert!(err.to_string().contains("16 MiB"));
    }
}

#[test]
fn video_probe_falls_back_to_track_duration_but_never_wraps_dimensions() {
    let mut probe = json!({"format":{"duration":"N/A"}, "streams":[{
        "index":0,"codec_type":"video","width":128,"height":72,"duration":"3.5",
        "avg_frame_rate":"N/A","r_frame_rate":"24/1","sample_aspect_ratio":"N:A"
    }]});
    let source = Source::from_probe(&probe).unwrap();
    assert_eq!(
        (source.duration, source.fps, source.size.width),
        (3.5, 24.0, 128)
    );
    probe["streams"][0]["width"] = json!((1u64 << 32) + 128);
    assert!(Source::from_probe(&probe).is_err());
}

// No checked-in media or network fixtures. Hosted builds without ffmpeg still
// exercise the parser tests. Local runs exercise the real executable boundary.
async fn fixture(silent: bool) -> Option<Vec<u8>> {
    for tool in [Tool::Probe, Tool::Decode] {
        let path = tool.executable().ok()?;
        let mut check = jcode_env::tokio_command(path);
        check.env_clear().args(["-hide_banner", "-protocols"]);
        let (out, _) = process::run(check, 8192).await.unwrap();
        if !out.split(|b| b.is_ascii_whitespace()).any(|v| v == b"fd") {
            return None;
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.mp4");
    let mut cmd = jcode_env::tokio_command(Tool::Decode.executable().unwrap());
    cmd.env_clear().args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-f",
        "lavfi",
        "-i",
    ]);
    if silent {
        cmd.arg("color=c=blue:s=960x480:r=1:d=36");
    } else {
        // A playable MP4 can also contain a selectable subtitle track. The
        // probe must accept it without including its text in any sample.
        let captions = dir.path().join("captions.srt");
        std::fs::write(&captions, "1\n00:00:00,000 --> 00:00:02,000\nCaption\n").unwrap();
        cmd.arg("color=c=blue:s=192x108:r=8:d=3,drawbox=x=96:y=0:w=96:h=108:color=red:t=fill")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=3", "-i"])
            .arg(captions)
            .args([
                "-map", "0:v", "-map", "1:a", "-map", "2:s", "-c:s", "mov_text", "-c:a", "aac",
            ]);
    }
    cmd.args(["-c:v", "mpeg4", "-threads", "1"]).arg(&path);
    process::run(cmd, 0).await.unwrap();
    eprintln!("Testing real ffmpeg/ffprobe with generated MP4, silent={silent}");
    Some(std::fs::read(path).unwrap())
}

#[tokio::test]
async fn real_captioned_mp4_metadata_cropped_frames_pcm_audio_and_preview() {
    use super::super::{Local, Reader};
    let Some(bytes) = fixture(false).await else {
        return;
    };
    let encoded = STANDARD.encode(&bytes);
    let meta = Local
        .sample("video/mp4", &encoded, Some(&metadata_call()))
        .await
        .unwrap();
    assert_eq!(
        meta,
        json!({"width":192,"height":108,"duration_seconds":3.0,"has_audio":true,"source_fps":8.0})
    );
    let mut call = read_call();
    let data = read(&bytes, &call).await.unwrap();
    let frames = data["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 4);
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(frame["timestamp_seconds"], 1.0 + i as f64 * 0.5);
        let encoded = frame["image_url"]
            .as_str()
            .unwrap()
            .strip_prefix("data:image/jpeg;base64,")
            .unwrap();
        let image = image::load_from_memory(&STANDARD.decode(encoded).unwrap())
            .unwrap()
            .to_rgb8();
        assert_eq!(image.dimensions(), (48, 36));
        assert!(
            image.get_pixel(4, 4)[0] > 220,
            "right half is red only after crop"
        );
    }
    let audio = &data["audio"];
    assert_eq!(audio["start_seconds"], 1.0);
    let wav = STANDARD
        .decode(
            audio["audio_url"]
                .as_str()
                .unwrap()
                .strip_prefix("data:audio/wav;base64,")
                .unwrap(),
        )
        .unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(wav.len(), 44 + 96_000);
    assert_eq!(&wav[40..44], &96_000_u32.to_le_bytes());
    assert!(wav[44..].iter().any(|b| *b != 0));
    call["start_seconds"] = json!(1.02);
    call["end_seconds"] = json!(1.25);
    call["modalities"] = json!(["frames"]);
    let out = read(&bytes, &call).await.unwrap();
    assert_eq!(out["frames"][0]["timestamp_seconds"], 1.125);
    assert!(out.get("audio").is_none());
    call["start_seconds"] = json!(1.0);
    call["end_seconds"] = json!(1.0125);
    call["modalities"] = json!(["audio"]);
    call["frames"] = Value::Null;
    let out = read(&bytes, &call).await.unwrap();
    assert!(out.get("frames").is_none());
    let encoded_wav = out["audio"]["audio_url"]
        .as_str()
        .unwrap()
        .strip_prefix("data:audio/wav;base64,")
        .unwrap();
    assert_eq!(STANDARD.decode(encoded_wav).unwrap().len(), 44 + 600);
    call["end_seconds"] = json!(1.012);
    let diagnostic = Local
        .sample("video/mp4", &encoded, Some(&call))
        .await
        .unwrap();
    assert!(diagnostic.as_str().unwrap().contains("12.5 milliseconds"));
    let previews = Local.sample("video/mp4", &encoded, None).await.unwrap();
    assert_eq!(previews.as_array().unwrap().len(), 12);
    assert_eq!(previews[11]["timestamp_seconds"], 2.75);
    assert!(
        previews[0]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,")
    );
}

#[tokio::test]
async fn real_sparse_silent_preview_and_invalid_media() {
    let Some(bytes) = fixture(true).await else {
        return;
    };
    let frames = preview(&bytes).await.unwrap();
    assert_eq!(frames.len(), 12);
    assert_eq!(frames[11].0, 33.0);
    let image = image::load_from_memory(&STANDARD.decode(&frames[0].1).unwrap()).unwrap();
    assert_eq!((image.width(), image.height()), (768, 384));
    let mut call = read_call();
    call["start_seconds"] = json!(34);
    call["end_seconds"] = json!(999);
    let out = read(&bytes, &call).await.unwrap();
    assert!(out.get("audio").is_none());
    assert_eq!(
        out["frames"].as_array().unwrap().len(),
        2,
        "do not repeat source frames"
    );
    call["frames"]["crop"]["x"] = json!(u32::MAX);
    assert!(
        read(&bytes, &call)
            .await
            .unwrap_err()
            .to_string()
            .contains("crop")
    );
    call["start_seconds"] = json!(0);
    call["end_seconds"] = json!(36);
    call["frames"]["fps"] = json!(60);
    assert_eq!(
        read(&bytes, &call).await.unwrap_err().to_string(),
        TOO_LARGE
    );
    call["frames"] = Value::Null;
    call["modalities"] = json!(["audio"]);
    assert!(
        read(&bytes, &call)
            .await
            .unwrap_err()
            .to_string()
            .contains("no audio")
    );
    let err = preview(b"ffconcat version 1.0\nfile '/private/file.mp4'\n")
        .await
        .unwrap_err();
    assert!(!dependency_error(&err));
    assert!(!err.to_string().contains("private"));
}
