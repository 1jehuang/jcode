//! The idle limit counts received bytes, not parsed events. The byte stream is
//! in memory and tokio's clock is paused, so no test waits for real time.
use super::*;
use bytes::Bytes;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(180);
const COMMENT: &str = ": OPENROUTER PROCESSING\n\n";
const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n";

/// Parse chunks that each arrive after a delay. The body then stays open and silent.
fn parsed(
    chunks: Vec<(Duration, &'static str)>,
    last_bytes: &Arc<Mutex<tokio::time::Instant>>,
) -> OpenRouterStream {
    let body = futures::stream::iter(chunks)
        .then(|(delay, chunk)| async move {
            tokio::time::sleep(delay).await;
            Ok(Bytes::from_static(chunk.as_bytes()))
        })
        .chain(futures::stream::pending());
    OpenRouterStream::new(
        note_received_bytes(body, Arc::clone(last_bytes)),
        "test/model".into(),
        Arc::new(Mutex::new(None)),
    )
}

#[tokio::test(start_paused = true)]
async fn keepalive_comments_extend_the_idle_window() {
    let start = tokio::time::Instant::now();
    let last_bytes = Arc::new(Mutex::new(start));
    let mut chunks = vec![(LIMIT / 2, COMMENT); 5];
    chunks.push((LIMIT / 2, ANSWER));
    let mut stream = parsed(chunks, &last_bytes);

    let event = next_event(&mut stream, &last_bytes, LIMIT).await;
    assert!(
        matches!(&event, Ok(Some(Ok(StreamEvent::TextDelta(text)))) if text == "done"),
        "{event:?}"
    );
    assert_eq!(start.elapsed(), LIMIT * 3);
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_goes_silent_still_times_out() {
    let start = tokio::time::Instant::now();
    let last_bytes = Arc::new(Mutex::new(start));
    let mut stream = parsed(vec![(LIMIT / 2, COMMENT)], &last_bytes);

    assert!(
        next_event(&mut stream, &last_bytes, LIMIT).await.is_err(),
        "no event was sent"
    );
    // The full limit after the comment, not after the start.
    let waited = start.elapsed();
    assert!(
        waited >= LIMIT * 3 / 2 && waited < LIMIT * 3 / 2 + Duration::from_secs(1),
        "{waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn time_the_consumer_spends_is_not_server_silence() {
    let last_bytes = Arc::new(Mutex::new(tokio::time::Instant::now()));
    let mut stream = parsed(vec![(LIMIT / 2, ANSWER)], &last_bytes);

    tokio::time::sleep(LIMIT * 2).await;
    let event = next_event(&mut stream, &last_bytes, LIMIT).await;
    assert!(
        matches!(&event, Ok(Some(Ok(StreamEvent::TextDelta(_))))),
        "{event:?}"
    );
}
