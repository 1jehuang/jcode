use super::*;
use crate::message::video::SUBMITTER;
use tokio::io::{DuplexStream, duplex, split};
use tokio::time::timeout;

const ORIGIN: &str = "11111111-2222-4333-8444-555555555555";
const OTHER: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const MIME: &str = "video/mp4";
// Only the MP4 signature is needed for transport and rejected-call tests.
const CLIP: &str = "AAAAGGZ0eXBpc29t";
const LIMIT: Duration = Duration::from_secs(5);
type Peer = BufReader<DuplexStream>;

fn reader(key: &str) -> RemoteVideoReader {
    RemoteVideoReader {
        scoped_session_id: key.into(),
        submitting_client_env: Some(ORIGIN.into()),
    }
}

async fn attach(key: &str, name: &str, origin: &str) -> Peer {
    let (client, peer) = duplex(8192);
    let (r, w) = split(client);
    let _closed = attach_named_session_worker_stream(
        key,
        Some(name.into()),
        Some(origin.into()),
        r,
        w,
        Some("/workspace".into()),
    )
    .await;
    BufReader::new(peer)
}

async fn receive(peer: &mut Peer) -> Frame {
    timeout(LIMIT, transport::read_frame(peer))
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

async fn reply(peer: &mut Peer, id: u64, metadata: Option<Value>, error: Option<&str>) {
    let mut line = serde_json::to_vec(&Frame::Result {
        id,
        output: String::new(),
        title: None,
        metadata,
        images: vec![],
        error: error.map(str::to_owned),
    })
    .unwrap();
    line.push(b'\n');
    peer.get_mut().write_all(&line).await.unwrap();
}

fn preview() -> Value {
    json!([{"timestamp_seconds":0.0, "image_url":"data:image/jpeg;base64,/9j/2Q=="}])
}

#[tokio::test]
async fn only_the_submitting_session_and_client_receive_the_clip() {
    let key = "video-a::shared";
    let other = "video-b::shared";
    register_session_worker(key, "exit 1", None);
    let mut other_tenant = attach(other, "device", ORIGIN).await;
    let captured = SUBMITTER
        .scope(Arc::new(reader(key)), async {
            assert!(
                tokio::spawn(async { SUBMITTER.try_with(Arc::clone).is_err() })
                    .await
                    .unwrap()
            );
            SUBMITTER.try_with(Arc::clone).unwrap()
        })
        .await;
    assert!(SUBMITTER.try_with(Arc::clone).is_err());
    assert!(captured.sample(MIME, CLIP, None).await.is_err());
    assert!(!CLIENTS.lock().await.contains_key(key));
    let mut peer = attach(key, "device", ORIGIN).await;
    let mut selected = attach(key, "active", OTHER).await;
    switch_env(key, "active").await.unwrap();
    assert!(!routes(METHOD, key));
    let mut sample = captured.sample(MIME, CLIP, None);
    assert!(futures::poll!(&mut sample).is_pending());
    let Frame::Call {
        id,
        name,
        input,
        session_id,
        working_dir,
        ..
    } = receive(&mut peer).await
    else {
        panic!()
    };
    assert_eq!(name, METHOD);
    assert_eq!(input, json!({"mime":MIME, "data":CLIP, "call":null}));
    assert_eq!(session_id, "shared");
    assert_eq!(working_dir, None);
    reply(&mut peer, id, Some(preview()), None).await;
    assert_eq!(sample.await.unwrap(), preview());
    for origin in [
        None,
        Some(""),
        Some("invalid"),
        Some("00000000-0000-0000-0000-000000000000"),
    ] {
        let mut missing = reader(key);
        missing.submitting_client_env = origin.map(str::to_owned);
        assert!(missing.sample(MIME, CLIP, None).await.is_err());
    }
    let _duplicate = attach(key, "duplicate", ORIGIN).await;
    assert!(
        captured
            .sample(MIME, CLIP, None)
            .await
            .unwrap_err()
            .to_string()
            .contains("ambiguous")
    );
    for untouched in [&mut other_tenant, &mut selected, &mut peer] {
        assert!(futures::poll!(Box::pin(transport::read_frame(untouched))).is_pending());
    }
    unregister_session_worker(key).await;
    unregister_session_worker(other).await;
}

#[tokio::test]
async fn bound_worker_returns_local_native_receipts_and_rejects_wrong_bindings() {
    // An invalid interval produces a model-facing receipt before FFmpeg is
    // invoked. This exercises both real transport halves even on FFmpeg-free CI.
    let call = json!({"type":"video_read_call", "id":"r1", "call_id":"c1", "video_id":"v1",
        "execution":"client", "status":"completed", "start_seconds":2, "end_seconds":1, "modalities":["audio"]});
    let expected = Local.sample(MIME, CLIP, Some(&call)).await.unwrap();
    assert!(expected.as_str().unwrap().contains("interval"));
    for session in [None, Some("wrong"), Some("clip")] {
        let key = "video-bound::clip";
        let peer = attach(key, "client", ORIGIN).await;
        let (r, w) = split(peer);
        let binding = session.map(|s| (s.to_string(), None));
        let task = tokio::spawn(worker::run_worker_bound(
            r,
            w,
            false,
            binding,
            Default::default(),
        ));
        let result = timeout(LIMIT, reader(key).sample(MIME, CLIP, Some(&call)))
            .await
            .unwrap();
        if session == Some("clip") {
            assert_eq!(result.unwrap(), expected);
        } else {
            assert!(result.is_err());
        }
        unregister_session_worker(key).await;
        timeout(LIMIT, task).await.unwrap().unwrap().unwrap();
    }
}

#[tokio::test]
async fn real_video_preview_metadata_and_audio_round_trip_when_ffmpeg_is_available() {
    for tool in ["ffmpeg", "ffprobe"] {
        let Ok(output) = jcode_env::tokio_command(tool)
            .arg("-protocols")
            .output()
            .await
        else {
            return;
        };
        if !output
            .stdout
            .split(|b| b.is_ascii_whitespace())
            .any(|word| word == b"fd")
        {
            return;
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.mp4");
    let status = jcode_env::tokio_command("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=96x48:r=4:d=1",
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=330:duration=1",
            "-c:a",
            "aac",
            "-c:v",
            "mpeg4",
            "-threads",
            "1",
        ])
        .arg(&path)
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let (mime, clip) = crate::message::video::load(&path).unwrap();
    let key = "video-real::clip";
    let (r, w) = split(attach(key, "client", ORIGIN).await);
    let task = tokio::spawn(worker::run_worker_bound(
        r,
        w,
        false,
        Some(("clip".into(), None)),
        Default::default(),
    ));
    let client = reader(key);
    let metadata = json!({"type":"video_metadata_call","id":"m1","call_id":"c1","video_id":"v1","execution":"client"});
    let dimensions = client.sample(&mime, &clip, Some(&metadata)).await.unwrap();
    assert_eq!(dimensions["width"], 96);
    assert_eq!(dimensions["has_audio"], true);
    let call = json!({"type":"video_read_call", "id":"r2", "call_id":"c2", "video_id":"v1",
        "execution":"client", "status":"completed", "start_seconds":0, "end_seconds":1,
        "modalities":["frames","audio"], "frames":{"fps":2}});
    let sample = client.sample(&mime, &clip, Some(&call)).await.unwrap();
    assert_eq!(sample["frames"].as_array().unwrap().len(), 2);
    assert!(sample["audio"]["audio_url"].as_str().unwrap().len() > 64_000);
    let preview = client.sample(&mime, &clip, None).await.unwrap();
    assert_eq!(preview.as_array().unwrap().len(), 4);
    eprintln!("Verified worker video RPC with generated MP4, native audio and preview");
    unregister_session_worker(key).await;
    timeout(LIMIT, task).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn only_inline_media_can_cross_the_worker_boundary() {
    let key = "video-inline::clip";
    let mut peer = attach(key, "client", ORIGIN).await;
    let reader = reader(key);
    for source in [
        "/private/file.mp4",
        "https://private/video",
        "file:///private",
    ] {
        assert!(reader.sample(MIME, source, None).await.is_err());
        assert!(
            sample_on_worker(true, json!({"mime":MIME,"data":source}))
                .await
                .is_err()
        );
        assert!(
            sample_on_worker(true, json!({"mime":MIME,"data":CLIP,"url":source}))
                .await
                .is_err()
        );
        let call = json!({"type":"video_read_call","video_id":"v1","file_id":source});
        assert!(reader.sample(MIME, CLIP, Some(&call)).await.is_err());
        assert!(
            sample_on_worker(true, json!({"mime":MIME,"data":CLIP,"call":call}))
                .await
                .is_err()
        );
        let call = json!({"type":"video_read_call","video_id":source});
        assert!(reader.sample(MIME, CLIP, Some(&call)).await.is_err());
    }
    assert!(futures::poll!(Box::pin(transport::read_frame(&mut peer))).is_pending());
    unregister_session_worker(key).await;
}

#[test]
fn remote_metadata_and_inline_media_are_bounded_and_checked() {
    let native = json!({"type":"video_read_call"});
    let mut result = json!({"frames":preview(),"audio":{"audio_url":"data:audio/wav;base64,UklGRgQAAABXQVZF", "start_seconds":0.0}});
    assert!(inline_reply(&result, Some(&native)));
    result["audio"]["audio_url"] = json!("https://private");
    assert!(!inline_reply(&result, Some(&native)));
    let metadata = json!({"type":"video_metadata_call"});
    let diagnostic = json!("Could not decode the video.");
    assert!(inline_reply(&diagnostic, Some(&native)));
    assert!(!inline_reply(&diagnostic, Some(&metadata)));
    let mut info =
        json!({"duration_seconds":2.0,"source_fps":12.0,"width":100,"height":50,"has_audio":true});
    assert!(inline_reply(&info, Some(&metadata)));
    assert!(!inline_reply(&info, Some(&native)));
    info["file_id"] = json!("external");
    assert!(!inline_reply(&info, Some(&metadata)));
    assert!(!inline_reply(
        &Value::Array(vec![preview()[0].clone(); 13]),
        None
    ));
    let mut invalid = preview();
    invalid[0]["image_url"] = json!("data:image/jpeg;base64,AAAA");
    assert!(!inline_reply(&invalid, None));
    invalid[0]["image_url"] = Value::String(format!(
        "data:image/jpeg;base64,{}",
        "A".repeat(MAX_SAMPLE_BYTES)
    ));
    assert!(!inline_reply(&invalid, None));
}

#[tokio::test]
async fn invalid_video_metadata_is_not_a_successful_decoder_receipt() {
    // Invalid call shape fails before any local decoder dependency is required.
    let call = json!({"type":"video_metadata_call", "execution":"client", "id":"m1",
        "video_id":"v1", "call_id":"c1", "status":"completed"});
    let result = Local.sample(MIME, CLIP, Some(&call)).await;
    assert!(
        result.is_err(),
        "metadata must be an object, not an error string"
    );
}

#[tokio::test]
async fn legacy_metadata_diagnostic_stops_at_the_submitting_worker_boundary() {
    let key = "video-metadata-error::clip";
    let mut peer = attach(key, "client", ORIGIN).await;
    let reader = reader(key);
    let call = json!({"type":"video_metadata_call", "execution":"client", "id":"m1",
        "video_id":"v1", "call_id":"c1"});
    let mut sample = reader.sample(MIME, CLIP, Some(&call));
    assert!(futures::poll!(&mut sample).is_pending());
    let Frame::Call { id, .. } = receive(&mut peer).await else {
        panic!()
    };
    reply(
        &mut peer,
        id,
        Some(json!("private decoder diagnostic")),
        None,
    )
    .await;
    assert_eq!(sample.await.unwrap_err().to_string(), METADATA_ERROR);
    unregister_session_worker(key).await;
}

#[tokio::test]
async fn only_an_exact_worker_decoder_failure_can_skip_a_preview() {
    let key = "video-decoder-error::clip";
    let mut peer = attach(key, "client", ORIGIN).await;
    let reader = reader(key);
    let metadata = json!({"type":"video_metadata_call", "video_id":"clip"});
    // The first reply is from the released worker that rejected captioned MP4s.
    let decode = "Could not decode the video. Try an MP4 with H.264 video.";
    for (call, error, cause) in [
        (None, decode, Some(PreviewUnavailable::Decode)),
        (
            None,
            "Video decoding timed out. Try a shorter interval.",
            Some(PreviewUnavailable::Timeout),
        ),
        (
            None,
            "Could not decode the video. Try an MP4 with H.264 video. PRIVATE",
            None,
        ),
        (
            None,
            "video requires a bound reverse worker for this session",
            None,
        ),
        (None, "hosted turn outcome unknown: PRIVATE", None),
        (Some(&metadata), decode, None),
    ] {
        let mut sample = reader.sample(MIME, CLIP, call);
        assert!(futures::poll!(&mut sample).is_pending());
        let Frame::Call { id, .. } = receive(&mut peer).await else {
            panic!()
        };
        reply(&mut peer, id, None, Some(error)).await;
        let failure = sample.await.unwrap_err();
        assert_eq!(failure.downcast_ref::<PreviewUnavailable>().copied(), cause);
        if let Some(cause) = cause {
            assert_eq!(failure.to_string(), cause.diagnostic());
        }
        assert!(!format!("{failure:#}").contains("PRIVATE"));
    }
    unregister_session_worker(key).await;
}

#[tokio::test]
async fn legacy_worker_requests_upgrade_and_replies_are_never_echoed() {
    let key = "video-legacy::clip";
    let mut peer = attach(key, "client", ORIGIN).await;
    let reader = reader(key);
    for (metadata, error, upgrade) in [
        (
            None,
            Some("tool `__video_sample` does not run in the execution environment"),
            true,
        ),
        (None, Some("unknown tool `__video_sample`"), true),
        (None, Some("private client diagnostic"), false),
        (
            Some(json!([{"timestamp_seconds":0,"image_url":"https://private"}])),
            None,
            false,
        ),
    ] {
        let mut sample = reader.sample(MIME, CLIP, None);
        assert!(futures::poll!(&mut sample).is_pending());
        let Frame::Call { id, .. } = receive(&mut peer).await else {
            panic!()
        };
        reply(&mut peer, id, metadata, error).await;
        let message = format!("{:#}", sample.await.unwrap_err());
        assert_eq!(message.contains("Upgrade"), upgrade);
        assert!(!message.contains("private"));
        assert!(!message.contains(CLIP));
    }
    unregister_session_worker(key).await;
}

#[tokio::test]
async fn expired_and_dropped_reads_cancel_only_their_own_request() {
    let key = "video-cancel::clip";
    let mut peer = attach(key, "client", ORIGIN).await;
    let reader = reader(key);
    let client = submitting_worker(key, ORIGIN).unwrap().unwrap();
    for expire in [true, false] {
        let mut sample = reader.sample(MIME, CLIP, None);
        assert!(futures::poll!(&mut sample).is_pending());
        let Frame::Call { id, .. } = receive(&mut peer).await else {
            panic!()
        };
        if expire {
            tokio::time::pause();
            assert!(sample.await.unwrap_err().to_string().contains("deadline"));
            tokio::time::resume();
        } else {
            drop(sample);
        }
        assert_eq!(client.pending_count(), 0);
        assert!(
            matches!(receive(&mut peer).await, Frame::Cancel { id: cancelled } if cancelled == id)
        );
        reply(&mut peer, id, None, Some("late")).await;
    }
    let mut sample = reader.sample(MIME, CLIP, None);
    assert!(futures::poll!(&mut sample).is_pending());
    let Frame::Call { id, .. } = receive(&mut peer).await else {
        panic!()
    };
    reply(&mut peer, id, Some(preview()), None).await;
    assert_eq!(sample.await.unwrap(), preview());
    let mut sample = reader.sample(MIME, CLIP, None);
    assert!(futures::poll!(&mut sample).is_pending());
    drop(peer);
    assert!(timeout(LIMIT, sample).await.unwrap().is_err());
    assert_eq!(client.pending_count(), 0);
    unregister_session_worker(key).await;
}
