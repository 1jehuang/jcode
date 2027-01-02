use super::*;

#[tokio::test(start_paused = true)]
async fn outer_handoff_owner_receives_real_search_results_without_nested_promotion() {
    use std::time::Duration;
    let start = tokio::time::Instant::now();
    let first = tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(8)).await;
        Ok(ToolOutput::new("first search result"))
    });
    let second = tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(9)).await;
        Ok(ToolOutput::new("second search result"))
    });
    let (first, second) = crate::tool::handoff::scope(async {
        tokio::join!(
            await_or_background_search(
                first,
                Duration::from_secs(5),
                "first".into(),
                "outer-search-first".into()
            ),
            await_or_background_search(
                second,
                Duration::from_secs(5),
                "second".into(),
                "outer-search-second".into()
            ),
        )
    })
    .await;
    assert_eq!(start.elapsed(), Duration::from_secs(9));
    for (result, expected) in [
        (first, "first search result"),
        (second, "second search result"),
    ] {
        let result = result.unwrap();
        assert_eq!(result.output, expected);
        assert!(
            result.metadata.is_none(),
            "the outer executor owns the only task ID"
        );
    }
}

#[tokio::test]
async fn foreground_budget_returns_fast_search_result_directly() {
    let handle = spawn_cancellable_search(|| Ok(ToolOutput::new("fast result")));
    let output = await_or_background_search(
        handle,
        std::time::Duration::from_secs(1),
        "fast search".to_string(),
        "agentgrep-fast-test".to_string(),
    )
    .await
    .expect("fast search should complete in foreground");

    assert_eq!(output.output, "fast result");
    assert!(output.metadata.is_none());
}

#[tokio::test]
async fn foreground_budget_promotes_slow_search_without_cancelling_it() {
    let handle = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        Ok(ToolOutput::new("eventual search result"))
    });
    let output = await_or_background_search(
        handle,
        std::time::Duration::from_millis(1),
        "slow search".to_string(),
        "agentgrep-slow-test".to_string(),
    )
    .await
    .expect("slow search should be promoted");
    let metadata = output.metadata.expect("expected background metadata");

    assert_eq!(metadata["background"], true);
    assert_eq!(metadata["timeout_promoted"], true);
    assert_eq!(metadata["foreground_timeout_ms"], 1);
    assert!(output.output.contains("continuing in background"));
    assert!(
        output
            .output
            .contains(crate::tool::BACKGROUND_WAIT_GUIDANCE)
    );
    assert!(!output.output.contains("Use `bg"));

    let task_id = metadata["task_id"].as_str().expect("task id");
    let finished = crate::background::global()
        .wait(task_id, std::time::Duration::from_secs(5), false)
        .await
        .expect("adopted search should complete");
    assert!(finished.task.notify && finished.task.wake);
    assert!(
        output
            .output
            .contains(crate::tool::background_delivery_notice(true))
    );
    let output_path = metadata["output_file"].as_str().expect("output path");
    let saved = tokio::fs::read_to_string(output_path)
        .await
        .expect("background manager should persist the eventual result");
    assert!(saved.contains("eventual search result"));
}
