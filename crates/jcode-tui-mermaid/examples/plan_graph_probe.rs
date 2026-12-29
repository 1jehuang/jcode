//! Render the real plan generator's output through the terminal pipeline:
//!   cargo run -p jcode-tui-mermaid --features renderer --example plan_graph_probe
use anyhow::Context;
use jcode_plan::{PlanItem, mermaid::swarm_plan_mermaid};
use std::process::ExitCode;

fn probe(name: &str, src: &str) -> bool {
    match jcode_tui_mermaid::render_mermaid_untracked(src, Some(100)) {
        jcode_tui_mermaid::RenderResult::Image { width, height, .. } => {
            println!("OK   {name}: {width}x{height}");
            true
        }
        jcode_tui_mermaid::RenderResult::Error(err) => {
            println!("FAIL {name}: {err}");
            false
        }
    }
}

fn main() -> anyhow::Result<ExitCode> {
    let minimal_ok = probe("minimal", "flowchart TD\nA-->B\n");
    let plan: Vec<PlanItem> = serde_json::from_str(
        r#"[
        {"id":"a-1", "content":"wire the bus tap", "priority":"normal", "status":"completed"},
        {"id":"b-2", "content":"carve the gallery band", "priority":"normal", "status":"running",
         "blocked_by":["a-1"], "assigned_to":"worker-fox"},
        {"id":"c-3", "content":"run the UI tests", "priority":"normal", "status":"queued",
         "blocked_by":["b-2"]}
    ]"#,
    )
    .context("invalid plan graph fixture")?;
    let graph = swarm_plan_mermaid(&plan).context("fixture produced no plan graph")?;
    let graph_ok = probe("plan-graph", &graph);
    Ok(if minimal_ok && graph_ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
