use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[test]
fn endpoint_requires_https_except_loopback() {
    for ok in [
        "https://stt.example.com/v1/audio/transcriptions",
        "http://127.0.0.1:8080/v1/audio/transcriptions",
        "http://localhost:8080/inference",
        "http://[::1]:9000/v1/audio/transcriptions",
    ] {
        assert!(validate_endpoint(ok).is_ok(), "{ok}");
    }
    for bad in [
        "",
        "not a url",
        "http://192.168.1.5:8080/v1/audio/transcriptions",
        "http://stt.example.com/v1/audio/transcriptions",
        "https://user:pass@stt.example.com/v1/audio/transcriptions",
        "https://stt.example.com/v1#frag",
        "ftp://127.0.0.1/x",
    ] {
        assert_eq!(
            validate_endpoint(bad).err(),
            Some(VoiceError::TranscriptionEndpointInvalid),
            "{bad}"
        );
    }
}

#[test]
fn wav_header_is_16k_mono_pcm16() {
    let bytes = wav(&[1, -1, 2]);
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 1);
    assert_eq!(
        u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
        16_000
    );
    assert_eq!(&bytes[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
        6
    );
    assert_eq!(bytes.len(), 50);
}

/// One-shot HTTP server: captures the request, answers with `body`.
async fn serve_once(
    status: &'static str,
    body: &'static str,
) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/audio/transcriptions",
        listener.local_addr().unwrap()
    );
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            request.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&request);
            if let Some(head_end) = text.find("\r\n\r\n") {
                let length = text[..head_end]
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if request.len() >= head_end + 4 + length {
                    break;
                }
            }
        }
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        request
    });
    (url, handle)
}

fn pcm_with(chunks: Vec<Vec<i16>>) -> mpsc::Receiver<Vec<i16>> {
    let (tx, rx) = mpsc::channel(chunks.len().max(1));
    for chunk in chunks {
        tx.try_send(chunk).unwrap();
    }
    rx
}

#[tokio::test]
async fn uploads_wav_with_model_and_key_then_reports_transcript() {
    let (url, server) = serve_once("200 OK", r#"{"text":" run the tests "}"#).await;
    let stt = LocalTranscriber::new(
        &url,
        "base.en".into(),
        Some("sk-local".into()),
        "Vocabulary: Jcode.",
    )
    .unwrap();
    let mut events = Vec::new();
    let cancel = Arc::new(AtomicBool::new(false));
    let text = stt
        .run(
            pcm_with(vec![vec![0; 1600], vec![5; 1600]]),
            &mut |e| events.push(e),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(text, "run the tests");
    assert!(matches!(events.as_slice(), [NariEvent::Transcript(t)] if t == "run the tests"));

    let request = String::from_utf8_lossy(&server.await.unwrap()).to_string();
    assert!(request.starts_with("POST /v1/audio/transcriptions "));
    assert!(
        request
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-local")
    );
    assert!(request.contains("name=\"file\"; filename=\"recording.wav\""));
    assert!(request.contains("RIFF"));
    assert!(request.contains("name=\"model\"\r\n\r\nbase.en"));
    assert!(request.contains("name=\"prompt\"\r\n\r\nVocabulary: Jcode."));
}

#[tokio::test]
async fn no_key_sends_no_authorization_header() {
    let (url, server) = serve_once("200 OK", r#"{"text":"hi"}"#).await;
    let stt = LocalTranscriber::new(&url, "whisper-1".into(), None, "").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    stt.run(pcm_with(vec![vec![1; 160]]), &mut |_| {}, &cancel)
        .await
        .unwrap();
    let request = String::from_utf8_lossy(&server.await.unwrap()).to_ascii_lowercase();
    assert!(!request.contains("authorization:"));
    assert!(!request.contains("name=\"prompt\""));
}

#[tokio::test]
async fn silence_skips_upload_and_errors_surface() {
    let stt = LocalTranscriber::new("http://127.0.0.1:9/x", "m".into(), None, "").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    // No audio: nothing to upload, empty transcript, no request made.
    assert_eq!(
        stt.run(pcm_with(vec![]), &mut |_| {}, &cancel).await,
        Ok(String::new())
    );

    let (url, _server) = serve_once("500 Internal Server Error", r#"{"error":"boom"}"#).await;
    let stt = LocalTranscriber::new(&url, "m".into(), None, "").unwrap();
    assert_eq!(
        stt.run(pcm_with(vec![vec![1; 160]]), &mut |_| {}, &cancel)
            .await,
        Err(VoiceError::Http(500))
    );

    let (url, _server) = serve_once("200 OK", r#"{"nope":1}"#).await;
    let stt = LocalTranscriber::new(&url, "m".into(), None, "").unwrap();
    assert_eq!(
        stt.run(pcm_with(vec![vec![1; 160]]), &mut |_| {}, &cancel)
            .await,
        Err(VoiceError::InvalidResponse)
    );
}

#[tokio::test]
async fn rejects_invalid_chunks_and_cancellation() {
    let stt = LocalTranscriber::new("http://127.0.0.1:9/x", "m".into(), None, "").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    assert_eq!(
        stt.run(pcm_with(vec![vec![]]), &mut |_| {}, &cancel).await,
        Err(VoiceError::InvalidAudio)
    );
    cancel.store(true, Ordering::SeqCst);
    assert_eq!(
        stt.run(pcm_with(vec![vec![1; 10]]), &mut |_| {}, &cancel)
            .await,
        Err(VoiceError::Cancelled)
    );
}

/// Answers every request with `prefix N` and counts them.
async fn serve_counting(prefix: &'static str) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/audio/transcriptions",
        listener.local_addr().unwrap()
    );
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = count.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    let read = stream.read(&mut buf).await.unwrap_or(0);
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(&buf[..read]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let body = format!(r#"{{"text":"{prefix} {n}"}}"#);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (url, count)
}

#[tokio::test]
async fn live_preview_shows_interim_text_while_audio_arrives() {
    let (url, count) = serve_counting("heard").await;
    let stt = LocalTranscriber::new(&url, "m".into(), None, "")
        .unwrap()
        .with_live_preview(true);
    let (tx, rx) = mpsc::channel(64);
    // About 2.4 s of audio delivered in real time, 100 ms per chunk.
    let feeder = tokio::spawn(async move {
        for _ in 0..24 {
            tx.send(vec![1i16; 1600]).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    });
    let mut events = Vec::new();
    let cancel = Arc::new(AtomicBool::new(false));
    let text = stt.run(rx, &mut |e| events.push(e), &cancel).await.unwrap();
    feeder.await.unwrap();
    let interim: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            NariEvent::Transcript(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    let uploads = count.load(Ordering::SeqCst);
    assert!(
        uploads >= 2,
        "expected previews plus a final upload, got {uploads}"
    );
    assert!(
        interim.len() >= 2,
        "expected interim and final text, got {interim:?}"
    );
    assert_eq!(
        interim.last(),
        Some(&text),
        "final text is the last revision"
    );
}

#[tokio::test]
async fn live_preview_is_off_by_default_and_skips_silence() {
    let (url, count) = serve_counting("x").await;
    let stt = LocalTranscriber::new(&url, "m".into(), None, "").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        for _ in 0..15 {
            tx.send(vec![1i16; 1600]).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    });
    stt.run(rx, &mut |_| {}, &cancel).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1, "only the final upload");

    // Enabled but no audio ever arrives: no preview uploads at all.
    let stt = stt.with_live_preview(true);
    let (tx, rx) = mpsc::channel::<Vec<i16>>(1);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1600)).await;
        drop(tx);
    });
    assert_eq!(stt.run(rx, &mut |_| {}, &cancel).await, Ok(String::new()));
    assert_eq!(count.load(Ordering::SeqCst), 1);
}
