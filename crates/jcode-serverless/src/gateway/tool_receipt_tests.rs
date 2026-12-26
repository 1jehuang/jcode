use super::*;
use tokio::io::AsyncReadExt;

fn start(id: &str, name: &str) -> LiveTurnEvent {
    LiveTurnEvent::ToolStart {
        id: id.into(),
        name: name.into(),
    }
}

fn done(id: &str, output: &str, is_error: bool) -> LiveTurnEvent {
    LiveTurnEvent::ToolDone {
        id: id.into(),
        output: output.into(),
        is_error,
    }
}

#[tokio::test]
async fn complete_receipts_need_no_metadata_and_never_count_failed_edits() {
    let progress = Arc::new(LiveProgress::default());
    let edit = "Edited f\n1- old\n1+ 界\n2+ 🦀";
    with_live_progress(progress.clone(), async {
        let report = live_event_reporter().unwrap();
        report(start("edit", "Edit"));
        report(done("edit", edit, false));
        report(done("failed", edit, true));
        report(done("empty", "", false));
        report(done("exact", &"x".repeat(MAX_LIVE_TOOL_OUTPUT), false));
    })
    .await;
    let p = progress.snapshot();
    assert!(
        serde_json::to_value(&*p)
            .unwrap()
            .get("truncated_tool_receipts")
            .is_none()
    );
    assert_eq!(p.tool_receipt(0, "Edit"), None);
    assert_eq!(p.tool_receipt(1, "Edit"), Some((edit.len(), Some((2, 1)))));
    assert_eq!(p.tool_receipt(2, "Edit"), Some((edit.len(), None)));
    assert_eq!(p.tool_receipt(3, "bash"), Some((0, None)));
    assert_eq!(
        p.tool_receipt(4, "bash"),
        Some((MAX_LIVE_TOOL_OUTPUT, None))
    );
    assert_eq!(p.tool_receipt(5, "bash"), None);
}

async fn progress_body(progress: &LiveProgress, probe: bool) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut peer = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let mut response = String::new();
    let (_, read) = tokio::join!(
        async {
            let (mut stream, _) = listener.accept().await.unwrap();
            progress.respond_progress(&mut stream, probe).await.unwrap();
        },
        peer.read_to_string(&mut response)
    );
    read.unwrap();
    response.split_once("\r\n\r\n").unwrap().1.to_owned()
}

#[tokio::test]
async fn cropped_receipts_survive_peer_reads_but_not_display_projections() {
    let registry = Arc::new(TurnCancellations::default());
    let active = registry.register("a", "s", "t").unwrap();
    let mut output = String::from("✓ f: modified\n1+ ");
    output.push_str(&"x".repeat(MAX_LIVE_TOOL_OUTPUT - 1 - output.len()));
    output.push_str("界\n\nFile diff:\n```diff\n@@ -1 +1,2 @@\n-old\n+private-tail\n+new\n```");
    with_live_progress(active.progress.clone(), async {
        let report = live_event_reporter().unwrap();
        let finish = live_event_reporter().unwrap();
        report(start("a", "functions.apply_patch"));
        report(start("b", "bash"));
        finish(done("a", &output, false));
        finish(done("b", &output, false));
        report(start("a", "patch"));
        finish(done("a", &output, true));
        finish(done("c", "", false));
    })
    .await;
    let bytes = output.len();
    let body = progress_body(&active.progress, false).await;
    assert!(!body.contains("private-tail"));
    let peer: LiveTurnProgress = serde_json::from_str(&body).unwrap();
    assert_eq!(peer.truncated_tool_receipts.len(), 3);
    assert_eq!(peer.tool_receipt(2, "patch"), Some((bytes, Some((2, 1)))));
    assert_eq!(peer.tool_receipt(3, "bash"), Some((bytes, None)));
    assert_eq!(peer.tool_receipt(5, "patch"), Some((bytes, None)));
    let LiveTurnEvent::ToolDone { output, .. } = &peer.events[2] else {
        panic!()
    };
    assert_eq!(
        output.strip_suffix(LIVE_TOOL_TRUNCATION).unwrap().len(),
        MAX_LIVE_TOOL_OUTPUT - 1
    );

    let mut legacy: serde_json::Value = serde_json::from_str(&body).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("truncated_tool_receipts");
    let mut legacy: LiveTurnProgress = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.tool_receipt(2, "patch"), None);
    assert_eq!(legacy.tool_receipt(6, "bash"), Some((0, None)));
    // The owner's cap need not match the reader's.
    legacy.events[2] = done(
        "a",
        &format!("✓ f\n1+ partial{LIVE_TOOL_TRUNCATION}"),
        false,
    );
    assert_eq!(legacy.tool_receipt(2, "patch"), None);

    assert!(
        !progress_body(&active.progress, true)
            .await
            .contains("truncated_tool_receipts")
    );
    assert!(
        registry
            .admin_progress("a", "s")
            .unwrap()
            .truncated_tool_receipts
            .is_empty()
    );
    for (after, offset) in [(None, 0), (Some((1, 0)), 1), (Some((99, 0)), 0)] {
        let (display, partial) = active.progress.result_progress(after);
        assert_eq!(partial, offset == 1);
        assert_eq!(display.events, peer.events[offset..]);
        assert!(display.truncated_tool_receipts.is_empty());
    }
}
