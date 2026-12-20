use super::*;

#[test]
fn roster_groups_working_agents_before_finished_ones() {
    let agents = vec![
        agent("fox", "running", Some("x"), Some(3)),
        agent("sheep", "completed", None, Some(300)),
    ];
    let todos = vec![
        assigned(todo("1", "queued", "pending", None), "fox"),
        assigned(todo("2", "finished", "completed", None), "sheep"),
    ];
    let rows = render(&todos, &agents, 120);
    let header = &rows[0];
    let fox = header.find('🦊').unwrap();
    let done = header.find("· ✓").unwrap();
    let sheep = header.find('🐑').unwrap();
    assert!(fox < done && done < sheep, "{header}");
    // Nobody working: just the done group.
    let all_done = vec![
        agent("fox", "completed", None, None),
        agent("sheep", "completed", None, None),
    ];
    let rows = render(&todos, &all_done, 120);
    assert!(
        rows[0].contains("✓ 🦊🐑") && !rows[0].contains('·'),
        "{:?}",
        rows[0]
    );
}

#[test]
fn failed_lane_blocks_its_phase_and_offers_retry() {
    let mut todos = grid_todos();
    todos[5].status = "in_progress".into(); // docs lane still open
    todos[5].assigned_to = Some("session_crab_1700000000".into());
    let agents = vec![agent("crab", "failed", Some("build failed"), Some(5))];
    let rows = render(&todos, &agents, 120);
    assert!(rows[0].contains("⏸ phase 1 blocked"), "{rows:?}");
    let docs = rows.iter().find(|r| r.contains("docs")).unwrap();
    assert!(docs.contains("✗ build failed · swarm retry"), "{rows:?}");
    // No failure: no blocked marker.
    let rows = render(&grid_todos(), &[], 120);
    assert!(!rows[0].contains("blocked"), "{rows:?}");
}

#[test]
fn live_worker_dot_spins_and_quiet_worker_turns_amber() {
    let agents = vec![
        agent("fox", "running", Some("justrust test"), Some(12)),
        agent("sheep", "completed", None, Some(300)),
    ];
    let rows = render(&live_lane_todos(), &agents, 120);
    let parser = rows.iter().find(|r| r.contains("parser")).unwrap();
    assert!(
        parser.starts_with("  ●") && parser.contains(LIVE_DOT_SENTINEL),
        "{rows:?}"
    );
    assert!(parser.contains("justrust test · 12s"), "{rows:?}");
    assert!(
        !rows
            .iter()
            .find(|r| r.contains("ui 🐑"))
            .unwrap()
            .contains(LIVE_DOT_SENTINEL),
        "finished lane does not spin: {rows:?}"
    );

    // The placeholder is swapped for a spinner frame on draw.
    crate::tui::markdown::set_center_code_blocks(false);
    let payload = serde_json::json!({
        "todos": live_lane_todos(), "plan": {}, "goals": [], "agents": agents
    });
    let msg = DisplayMessage::todos(payload.to_string());
    let mut lines = render_pinned_todos_message(&msg, 120, crate::config::DiffDisplayMode::Off);
    animate_lane_spinners(&mut lines);
    let text: String = lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
        .collect();
    assert!(!text.contains(LIVE_DOT_SENTINEL), "sentinel replaced");

    // Quiet for over two minutes: amber age instead of a plain one.
    let quiet = vec![agent("fox", "running", Some("justrust test"), Some(200))];
    let rows = render(&live_lane_todos(), &quiet, 120);
    assert!(
        rows.iter().any(|r| r.contains("justrust test · quiet 3m")),
        "{rows:?}"
    );
}
