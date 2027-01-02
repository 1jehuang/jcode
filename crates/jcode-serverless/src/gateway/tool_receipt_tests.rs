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
async fn worker_card_churn_keeps_one_card_and_stable_recovery_offsets() {
    use LiveTurnEvent as E;
    let progress = Arc::new(LiveProgress::default());
    // One large plan, not 256 different conversations. Replaying the full
    // card on every tool transition used to exceed a peer read in minutes.
    let plan = "x".repeat(157_160);
    let card = |n| E::Todos {
        payload: format!(r#"{{"plan":"{plan}","step":{n}}}"#),
    };
    let output = "y".repeat(MAX_LIVE_TOOL_OUTPUT + 1);
    with_live_progress(progress.clone(), async {
        let report = live_event_reporter().unwrap();
        report(card(0));
        assert!(!progress.snapshot().observed_work());
        LiveVaultSync::capture().worker_dispatched();
        report(start("a", "bash"));
        for n in 1..=128 {
            report(card(n));
        }
        report(done("a", &output, false));
        for n in 129..=255 {
            report(card(n));
        }
        report(E::Text {
            text: "done".into(),
        });
    })
    .await;
    let retained: usize = progress
        .snapshot()
        .events
        .iter()
        .map(|e| match e {
            E::Todos { payload } => payload.capacity(),
            _ => 0,
        })
        .sum();
    let body = progress_body(&progress, false).await;
    eprintln!(
        "retained card bytes: {retained}, full progress bytes: {}",
        body.len()
    );
    assert!(retained < 2 * plan.len());
    assert!(body.len() < 2 * plan.len());
    let peer: LiveTurnProgress = serde_json::from_str(&body).unwrap();
    assert!(peer.committed && peer.observed_work());
    assert_eq!(peer.events.len(), 259);
    assert_eq!(peer.events[1], start("a", "bash"));
    assert_eq!(peer.tool_receipt(130, "bash"), Some((output.len(), None)));
    assert_eq!(peer.events[257], card(255));
    assert!(peer.events.iter().enumerate().all(|(i, e)| {
        matches!(i, 1 | 130 | 257 | 258) || matches!(e, E::Text { text } if text.is_empty())
    }));
    // A viewer may have already applied an older card in an SSE frame. Its
    // exact event count must find the same tool and the replacement card.
    for cursor in [0, 1, 130, 131, 257, 258, 259] {
        let (suffix, partial) = progress.result_progress(Some((cursor, 0)));
        assert!(partial);
        assert_eq!(suffix.events, peer.events[cursor..]);
    }
}

#[tokio::test]
async fn card_only_progress_never_claims_work_before_dispatch() {
    let progress = Arc::new(LiveProgress::default());
    with_live_progress(progress.clone(), async {
        let report = live_event_reporter().unwrap();
        for payload in ["first", "changed"] {
            report(LiveTurnEvent::Todos {
                payload: payload.into(),
            });
        }
    })
    .await;
    for probe in [false, true] {
        let peer: LiveTurnProgress =
            serde_json::from_str(&progress_body(&progress, probe).await).unwrap();
        assert!(!peer.observed_work());
    }
}

#[tokio::test(start_paused = true)]
async fn stalled_snapshot_reader_expires_without_marking_the_live_stream_lost() {
    let progress = LiveProgress::default();
    progress.snapshot().text = "x".repeat(4096);
    let (mut writer, _reader) = tokio::io::duplex(512);
    let snapshot = progress.snapshot().clone();
    let start = tokio::time::Instant::now();
    let error = snapshot
        .write_snapshot(&mut writer, "200 OK", "")
        .await
        .unwrap_err();
    assert!(error.is::<tokio::time::error::Elapsed>());
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    assert!(!progress.snapshot().delivery_lost);
}

#[tokio::test]
async fn cropping_an_output_releases_its_large_backing_allocation() {
    let progress = Arc::new(LiveProgress::default());
    let bytes = 4 * 1024 * 1024;
    with_live_progress(progress.clone(), async {
        live_event_reporter().unwrap()(done("a", &"x".repeat(bytes), false));
    })
    .await;
    let p = progress.snapshot();
    let LiveTurnEvent::ToolDone { output, .. } = &p.events[0] else {
        panic!()
    };
    assert_eq!(p.tool_receipt(0, "bash"), Some((bytes, None)));
    assert!(output.capacity() <= MAX_LIVE_TOOL_OUTPUT + LIVE_TOOL_TRUNCATION.len());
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
