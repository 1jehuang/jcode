use super::*;

pub(super) fn rerank_output_size(rows: &[(String, Vec<String>, String, usize, usize)]) -> usize {
    rows.iter().map(|(_, _, _, _, output)| output).sum()
}

#[test]
fn rerank_cost_counts_the_whole_reply() -> Result<()> {
    let _lock = jcode::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let reply = r#"{"used":[1],"note":"yes"}"#;
    let (_, note) = parse_synth_response(reply, 1);
    let rows = [
        ("q1".into(), vec![], String::new(), 100, "[1]".len()),
        ("q2".into(), vec![], note, 100, reply.len()),
    ];
    assert_eq!(rerank_output_size(&rows), "[1]".len() + reply.len());
    Ok(())
}

pub(super) fn is_empty_gold(record: Option<&Vec<String>>) -> bool {
    record.is_some_and(Vec::is_empty)
}

#[test]
fn unjudged_queries_are_not_empty_gold() -> Result<()> {
    let _lock = jcode::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    assert!(!is_empty_gold(None));
    assert!(is_empty_gold(Some(&vec![])));
    assert!(!is_empty_gold(Some(&vec!["m".into()])));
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
