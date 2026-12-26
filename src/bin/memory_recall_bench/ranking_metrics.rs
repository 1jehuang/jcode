use super::*;

pub(super) fn scored_injections(
    scores: Option<&Vec<(String, f32)>>,
    threshold: f32,
    limit: usize,
) -> Option<Vec<String>> {
    let mut scored = scores?.clone();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    Some(
        scored
            .into_iter()
            .filter(|(_, s)| *s >= threshold)
            .take(limit)
            .map(|(id, _)| id)
            .collect(),
    )
}

#[test]
fn unscored_queries_do_not_count_as_clean() -> Result<()> {
    let _lock = jcode::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    assert_eq!(scored_injections(None, 80.0, 5), None);
    let scores = vec![("m".into(), 50.0)];
    assert_eq!(scored_injections(Some(&scores), 80.0, 5), Some(vec![]));
    assert_eq!(
        scored_injections(Some(&scores), 40.0, 5),
        Some(vec!["m".into()])
    );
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
