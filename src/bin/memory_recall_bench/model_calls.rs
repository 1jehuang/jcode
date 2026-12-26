use super::*;
use futures::stream::{self, StreamExt};

type RerankRow = (String, Vec<String>, String, usize, usize);

async fn retry(
    action: &str,
    qid: &str,
    complete: impl AsyncFn() -> Result<String>,
) -> Option<String> {
    if let Ok(reply) = complete().await {
        return Some(reply);
    }
    #[cfg(not(test))]
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    match complete().await {
        Ok(reply) => Some(reply),
        Err(e) => {
            eprintln!("{action} failed for {qid}: {e}");
            None
        }
    }
}

pub(super) async fn judge_inputs(
    inputs: Vec<JudgeInput>,
    concurrency: usize,
    complete: &impl AsyncFn(&str, &str) -> Result<String>,
) -> Result<()> {
    let queries = inputs.len();
    let results = stream::iter(inputs)
        .map(|input| async move {
            let prompt = build_judge_prompt(&input);
            let resp = retry("judge", &input.qid, || complete(JUDGE_SYSTEM, &prompt)).await?;
            let relevant_ids = parse_judge_response(&resp, input.candidates.len())
                .into_iter()
                .map(|i| input.candidates[i].id.clone())
                .collect();
            Some(GoldRecord {
                qid: input.qid,
                relevant_ids,
            })
        })
        .buffer_unordered(concurrency)
        .filter_map(futures::future::ready)
        .collect::<Vec<_>>()
        .await;

    let out_path = bench_root().join("labels/gold.jsonl");
    anyhow::ensure!(
        !results.is_empty(),
        "no query was judged; {} was not changed",
        out_path.display()
    );
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = String::new();
    let mut with_rel = 0usize;
    let mut total = 0usize;
    for g in &results {
        if !g.relevant_ids.is_empty() {
            with_rel += 1;
        }
        total += g.relevant_ids.len();
        out.push_str(&serde_json::to_string(g)?);
        out.push('\n');
    }
    std::fs::write(&out_path, out)?;
    println!(
        "Judged {} of {queries} queries -> {} ({with_rel} with >=1 relevant, {total} total labels)",
        results.len(),
        out_path.display()
    );
    Ok(())
}

pub(super) async fn rerank_jobs(
    jobs: Vec<ExtractionJob>,
    config: &str,
    concurrency: usize,
    complete: &impl AsyncFn(&str, &str) -> Result<String>,
) -> Result<Vec<RerankRow>> {
    let job_count = jobs.len();
    let raw = stream::iter(jobs)
        .map(|(qid, query, cands)| async move {
            let n = cands.len();
            let (system, prompt) = match config {
                "llm_synth" => (LLM_SYNTH_SYSTEM, build_synth_prompt(&query, &cands)),
                "llm_strict" => (
                    LLM_RERANK_STRICT_SYSTEM,
                    build_rerank_prompt(&query, &cands),
                ),
                "llm_judge" => (JUDGE_SYSTEM, build_rerank_prompt(&query, &cands)),
                _ => (LLM_RERANK_SYSTEM, build_rerank_prompt(&query, &cands)),
            };
            let prompt_chars = system.len() + prompt.len();
            let resp = retry("llm_rerank", &qid, || complete(system, &prompt)).await?;
            let (kept, note) = if config == "llm_synth" {
                parse_synth_response(&resp, n)
            } else {
                (parse_rerank_response(&resp, n), String::new())
            };
            let mut ranked_ids: Vec<_> = kept.iter().map(|&i| cands[i].0.clone()).collect();
            if config == "llm_rerank_padded" {
                let kept_set: HashSet<_> = kept.into_iter().collect();
                for (i, (id, _)) in cands.iter().enumerate() {
                    if !kept_set.contains(&i) {
                        ranked_ids.push(id.clone());
                    }
                }
            }
            let note_chars = note.len();
            Some((qid, ranked_ids, note, prompt_chars, note_chars))
        })
        .buffer_unordered(concurrency)
        .filter_map(futures::future::ready)
        .collect::<Vec<_>>()
        .await;
    anyhow::ensure!(
        job_count == 0 || !raw.is_empty(),
        "every {config} model call failed"
    );
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn judge_retries_preserve_gold_on_failure_and_save_empty_success() -> Result<()> {
        let _lock = jcode::storage::lock_test_env();
        let home = tempfile::tempdir()?;
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let _root = jcode_env::EnvVarGuard::set("MEMORY_BENCH_DIR", home.path());
        let path = home.path().join("labels/gold.jsonl");
        std::fs::create_dir(home.path().join("labels"))?;
        let original = "{\"qid\":\"old\",\"relevant_ids\":[\"m\"]}\n";
        std::fs::write(&path, original)?;
        let input = || JudgeInput {
            qid: "q".into(),
            query: "query".into(),
            candidates: vec![PoolCandidate {
                id: "m".into(),
                content: "memory".into(),
                retrievers: vec![],
            }],
        };
        let calls = Cell::new(0);
        let run = || {
            futures::executor::block_on(judge_inputs(vec![input()], 1, &async |_, _| {
                calls.set(calls.get() + 1);
                if calls.get() == 4 {
                    Ok("[]".into())
                } else {
                    anyhow::bail!("offline");
                }
            }))
        };
        let failed = run();
        assert_eq!(calls.get(), 2);
        assert_eq!(std::fs::read_to_string(&path)?, original);
        assert!(failed.is_err());
        run()?;
        assert_eq!(calls.get(), 4);
        let gold: GoldRecord = serde_json::from_str(&std::fs::read_to_string(path)?)?;
        assert_eq!(gold.qid, "q");
        assert!(gold.relevant_ids.is_empty());
        Ok(())
    }

    #[test]
    fn rerank_retries_omit_failures_but_keep_empty_successes() -> Result<()> {
        let _lock = jcode::storage::lock_test_env();
        let home = tempfile::tempdir()?;
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let calls = Cell::new(0);
        let job = |id: &str| {
            (
                id.into(),
                "query".into(),
                vec![("m".into(), "memory".into())],
            )
        };
        let run = |jobs| {
            futures::executor::block_on(rerank_jobs(jobs, "llm_rerank", 1, &async |_, _| {
                calls.set(calls.get() + 1);
                if calls.get() == 6 {
                    Ok("[]".into())
                } else {
                    anyhow::bail!("offline");
                }
            }))
        };
        let failed = run(vec![job("failed")]);
        assert_eq!(calls.get(), 2);
        let rows = run(vec![job("failed"), job("empty")])?;
        assert_eq!(calls.get(), 6);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "empty");
        assert!(rows[0].1.is_empty());
        assert!(failed.is_err());
        Ok(())
    }
}
