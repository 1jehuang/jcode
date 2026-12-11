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
    let refs: Vec<_> = todos.iter().collect();
    let header = render_todo_stage_status_header(&refs, &agents, "", 120, true).to_string();
    assert!(!render(&todos, &agents, 120)[0].contains('🦊'));
    let fox = header.find('🦊').unwrap();
    let done = header.find("· ✓").unwrap();
    let sheep = header.find('🐑').unwrap();
    assert!(fox < done && done < sheep, "{header}");
    // Nobody working: just the done group.
    let all_done = vec![
        agent("fox", "completed", None, None),
        agent("sheep", "completed", None, None),
    ];
    let header = render_todo_stage_status_header(&refs, &all_done, "", 120, true).to_string();
    assert!(
        header.contains("✓ 🦊🐑") && !header.contains('·'),
        "{header}"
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
