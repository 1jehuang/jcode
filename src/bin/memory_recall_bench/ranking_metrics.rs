use super::*;

#[test]
fn scoring_backend_respects_override_and_model() -> Result<()> {
    let _lock = jcode::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    assert_eq!(
        scoring_sidecar("custom", Some("openai")).backend_name(),
        "openai"
    );
    assert_eq!(scoring_sidecar("gpt-test", None).backend_name(), "openai");
    assert_eq!(
        scoring_sidecar("gpt-test", Some("claude")).backend_name(),
        "claude"
    );
    assert_eq!(
        scoring_sidecar("claude-test", None).backend_name(),
        "claude"
    );
    Ok(())
}

pub(super) fn precision_at(ranked: &[String], rel: &HashSet<&String>, k: usize) -> f32 {
    let denom = ranked.len().min(k);
    if denom == 0 {
        return 0.0;
    }
    let hit = ranked.iter().take(k).filter(|id| rel.contains(id)).count();
    hit as f32 / denom as f32
}

pub(super) fn reciprocal_rank(ranked: &[String], rel: &HashSet<&String>) -> f32 {
    for (i, id) in ranked.iter().enumerate() {
        if rel.contains(id) {
            return 1.0 / (i as f32 + 1.0);
        }
    }
    0.0
}

pub(super) fn ndcg_at(ranked: &[String], rel: &HashSet<&String>, k: usize) -> f32 {
    let mut dcg = 0.0;
    for (i, id) in ranked.iter().take(k).enumerate() {
        if rel.contains(id) {
            dcg += 1.0 / ((i as f32 + 2.0).ln() / 2f32.ln());
        }
    }
    let ideal_hits = rel.len().min(k);
    let mut idcg = 0.0;
    for i in 0..ideal_hits {
        idcg += 1.0 / ((i as f32 + 2.0).ln() / 2f32.ln());
    }
    if idcg == 0.0 { 0.0 } else { dcg / idcg }
}

// ---------------- helpers ----------------
