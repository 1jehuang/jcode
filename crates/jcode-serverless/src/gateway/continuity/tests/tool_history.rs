use super::*;

#[tokio::test]
async fn tool_details_are_only_negotiated_on_mobile_history_reads() -> Result<()> {
    let f = Fixture::start().await?;
    for header in ["x-jcode-phone-tool-intents", "x-jcode-phone-tool-metrics"] {
        for invalid in [
            f.read(ID).header(header, "1"),
            f.view().header(header, "1").header(header, "1"),
            f.view().header(header, "other"),
            f.client
                .get(f.url(&format!("/v1/sessions/{ID}/turns/{FIRST}/progress")))
                .header("x-jcode-continuity-view", "mobile")
                .header(header, "1"),
        ] {
            assert_eq!(invalid.send().await?.status(), 400);
        }
        assert_eq!(
            f.read(ID)
                .header("x-jcode-continuity-view", "mobile")
                .header(header, "1")
                .send()
                .await?
                .status(),
            401
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    }
    Ok(())
}

#[tokio::test]
async fn mobile_keeps_the_failure_glyph_on_reopening_a_committed_turn() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "failed-check")
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let legacy = f.wait_for("ready").await?;
    let saved = &legacy["history"]["messages"][1];
    assert_eq!(saved["role"], "tool");
    let current: Value = f
        .view()
        .header("x-jcode-phone-tool-metrics", "1")
        .header(
            "x-jcode-continuity-known",
            legacy["cursor"].as_str().unwrap(),
        )
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut expected = saved.clone();
    expected["role"] = "tool_error".into();
    assert_eq!(current["history"]["messages"][1], expected);
    assert_eq!(
        current["history"]["messages"][2]["content"],
        "done on gateway"
    );
    Ok(())
}

#[tokio::test]
async fn mobile_follows_tools_in_place_before_a_native_turn_finishes() -> Result<()> {
    let f = Fixture::start().await?;
    let stream = f
        .desktop(FIRST, "tools")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    let started = || tokio::time::timeout(Duration::from_secs(3), f.started.notified());
    started().await?;
    let active = f.wait_for("active").await?;
    let messages = &active["history"]["messages"];
    assert_eq!(messages[1]["content"], "Checking now.");
    assert_eq!(
        messages[2],
        json!({"role":"tool_running", "content":"", "tool":{"id":"one","name":"read"}})
    );
    assert_eq!(
        messages[3],
        json!({"role":"tool_start", "content":"", "tool":{"id":"two","name":"bash"}})
    );
    assert!(!active.to_string().contains("private"));
    let read = || {
        f.view().header(
            "x-jcode-continuity-known",
            active["cursor"].as_str().unwrap(),
        )
    };
    let same: Value = read().send().await?.error_for_status()?.json().await?;
    assert!(same.get("history").is_none());
    // Opting in must revalidate an older app's cursor, even mid-call.
    let detailed = |cursor: &Value| {
        f.view()
            .header("x-jcode-phone-tool-intents", "1")
            .header("x-jcode-continuity-known", cursor.as_str().unwrap())
    };
    let first: Value = detailed(&active["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let tools = &first["history"]["messages"];
    assert_eq!(tools[2]["role"], "tool_running");
    assert_eq!(
        tools[2]["tool"]["input"],
        json!({"intent":"Read the report"})
    );
    assert_eq!(tools[3], messages[3]); // The second JSON object is incomplete.
    assert!(!first.to_string().contains("private"));
    let with_metrics = |cursor: &Value| detailed(cursor).header("x-jcode-phone-tool-metrics", "1");
    let running: Value = with_metrics(&first["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        running["history"], first["history"],
        "inputs never count as output"
    );
    f.finish.notify_one();
    started().await?;
    // Only the intent changed. The legacy cursor remains valid.
    let same: Value = read().send().await?.error_for_status()?.json().await?;
    assert!(same.get("history").is_none());
    let preparing: Value = detailed(&first["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let cards = &preparing["history"]["messages"];
    assert_eq!(cards[2], tools[2]);
    assert_eq!(cards[3]["role"], "tool_start");
    assert_eq!(cards[3]["tool"]["input"], json!({"intent":"Run the tests"}));
    assert!(!preparing.to_string().contains("private"));
    let hit: Value = detailed(&preparing["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(hit.get("history").is_none());
    f.finish.notify_one();
    started().await?;
    let next: Value = read().send().await?.error_for_status()?.json().await?;
    assert_eq!(next["state"], "active");
    assert_ne!(next["cursor"], active["cursor"]);
    let rows = next["history"]["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[2]["tool"], messages[2]["tool"]);
    assert_eq!(rows[2]["role"], "tool");
    assert_eq!(rows[3]["tool"], messages[3]["tool"]);
    assert_eq!(rows[3]["role"], "tool_failed");
    assert!(!next.to_string().contains("private"));
    let done: Value = detailed(&preparing["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    for (index, role) in [(2, "tool_succeeded"), (3, "tool_failed")] {
        let row = &done["history"]["messages"][index];
        assert_eq!(row["role"], role);
        assert_eq!(row["tool"], cards[index]["tool"]);
        assert_eq!(row["content"], "");
    }
    assert!(!done.to_string().contains("private"));
    let results: Value = with_metrics(&done["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut expected = done["history"].clone();
    for index in [2, 3] {
        expected["messages"][index]["tool"]["input"]["output_bytes"] =
            json!("private output".len());
    }
    assert_eq!(results["history"], expected);
    assert!(!results.to_string().contains("private"));
    let hit: Value = with_metrics(&results["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(hit.get("history").is_none());
    assert_eq!(f.wait_for("active").await?["history"], next["history"]);
    f.finish.notify_one();
    started().await?;
    let continuing = f.wait_for("active").await?;
    let continued = continuing["history"]["messages"].as_array().unwrap();
    assert_eq!(&continued[..4], rows);
    assert_eq!(continued[4]["content"], "Continuing.");
    let desktop: Value = f
        .read(ID)
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(desktop.get("history").is_none());
    f.finish.notify_one();
    let _ = stream.bytes().await?;
    let committed = f.wait_for("ready").await?;
    assert_eq!(
        committed["history"]["messages"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        committed["history"]["messages"][1]["content"],
        "done on gateway"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}
