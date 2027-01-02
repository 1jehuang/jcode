use super::*;

/// Serves one claim, the raw attachment, then the completion.
async fn deliver_reference(status: u16, clip: Vec<u8>) -> (Result<bool>, FakeHost, Vec<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut claim = message("session_a", "watch this");
        claim["command"]["images"] = serde_json::json!([{
            "media_type": "video/mp4",
            "attachment_id": "0f0e0d0c-0b0a-4908-8706-050403020100"
        }]);
        let replies = [
            (200, claim.to_string().into_bytes()),
            (status, clip),
            (200, b"{}".to_vec()),
        ];
        let mut lines = Vec::new();
        for (status, body) in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            loop {
                let mut chunk = [0u8; 4096];
                let n = socket.read(&mut chunk).await.unwrap();
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw).to_ascii_lowercase();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                    if raw.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            lines.push(String::from_utf8_lossy(&raw).into_owned());
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            // An oversize reply is abandoned by the client partway through.
            let _ = socket.write_all(&body).await;
        }
        lines
    });
    let host = FakeHost {
        live: vec![live("session_a", false)],
        accepts_images: true,
        ..Default::default()
    };
    let result = run_local_once(&reqwest::Client::new(), &base, "k", "laptop", &host).await;
    (result, host, server.await.unwrap())
}

#[tokio::test]
async fn referenced_video_is_downloaded_whole_before_delivery() {
    let mut clip = vec![7u8; crate::message::video::MAX_BYTES];
    clip[4..8].copy_from_slice(b"ftyp");
    let (result, host, requests) = deliver_reference(200, clip.clone()).await;
    assert!(result.unwrap());
    assert!(
        requests[1]
            .starts_with("GET /mobile/commands/attachments/0f0e0d0c-0b0a-4908-8706-050403020100 ")
    );
    assert!(requests[1].contains("Bearer k"));
    assert!(requests[2].contains("\"status\":\"done\""));
    use base64::Engine;
    let images = host.images.lock().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].0, "video/mp4");
    assert!(
        base64::engine::general_purpose::STANDARD
            .decode(&images[0].1)
            .unwrap()
            == clip
    );
}

#[tokio::test]
async fn missing_oversize_or_mislabeled_reference_fails_without_a_text_only_prompt() {
    let mut oversize = vec![0u8; crate::message::video::MAX_BYTES + 1];
    oversize[4..8].copy_from_slice(b"ftyp");
    for (status, body) in [
        (404, vec![]),
        (200, oversize),
        (200, b"not a video".to_vec()),
    ] {
        let (result, host, requests) = deliver_reference(status, body).await;
        assert!(result.unwrap());
        assert!(host.delivered.lock().unwrap().is_empty());
        assert!(requests[2].contains("\"status\":\"failed\""));
    }
}
