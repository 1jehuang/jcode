//! CarpAI Performance Baseline Benchmarks
//!
//! Run: cargo bench --bench performance_baseline

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Benchmark 1: Agent Turn Latency (framework overhead, no real LLM call)
// ---------------------------------------------------------------------------
fn bench_agent_turn_latency(c: &mut Criterion) {
    use carpai_core::agent_loop::execute_agent_turn;
    use carpai_core::build_local_agent_context;
    use carpai_core::config::CoreConfig;

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut group = c.benchmark_group("agent_turn");
    group.measurement_time(Duration::from_secs(30));

    group.bench_function("build_context_execute_overhead", |b| {
        b.to_async(&rt).iter(|| async {
            // Measures framework overhead: context building + session I/O
            // No real LLM call — SidecarInferenceBackend is not initialized
            let config = CoreConfig::default();
            let ctx = build_local_agent_context(&config);
            let output = execute_agent_turn(&ctx, "benchmark request").await;
            black_box(output.is_ok())
        })
    });
    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark 2: Context Builder Latency (CacheAwareContextBuilder)
// ---------------------------------------------------------------------------
fn bench_context_builder(c: &mut Criterion) {
    use carpai_core::completion::cache_aware::CacheAwareContextBuilder;

    c.bench_function("build_context_10_turns", |b| {
        b.iter(|| {
            let mut builder = CacheAwareContextBuilder::new(
                "You are CarpAI, an expert programming assistant."
            );
            for i in 0..10 {
                builder.start_turn();
                builder.add_user_message(format!("Question {}: write a function", i));
                builder.add_assistant_message(format!("Answer {}: here is the code...", i));
                builder.finalize_turn();
            }
            let messages = builder.build();
            black_box(messages.len())
        })
    });

    c.bench_function("prefix_check_100_iterations", |b| {
        b.iter(|| {
            let mut builder = CacheAwareContextBuilder::new("stable system prompt");
            for _ in 0..100 {
                builder.add_user_message("dynamic content");
                builder.build();
            }
            black_box(builder.stable_prefix_count())
        })
    });
}

// ---------------------------------------------------------------------------
// Benchmark 3: Session JSONL I/O
// ---------------------------------------------------------------------------
fn bench_session_io(c: &mut Criterion) {
    use carpai_core::local_file_session_store::LocalFileSessionStore;
    use carpai_internal::*;
    use tempfile::tempdir;

    let rt = tokio::runtime::Runtime::new().unwrap();

    c.bench_function("session_create_append_load_100", |b| {
        b.to_async(&rt).iter(|| async {
            let dir = tempdir().unwrap();
            let store = LocalFileSessionStore::new(dir.into_path());
            let meta = SessionMeta::default();
            let id = store.create_session(meta).await.unwrap();
            for i in 0..100 {
                let msg = StoredMessage {
                    id: format!("msg-{}", i),
                    role: MessageRole::User,
                    content: vec![ContentBlock::Text { text: format!("message {}", i) }],
                    timestamp: chrono::Utc::now(),
                    token_usage: None,
                    model: None,
                };
                store.append_messages(&id, vec![msg]).await.unwrap();
            }
            let loaded = store.load_session(&id).await.unwrap();
            black_box(loaded.unwrap().messages.len())
        })
    });

    c.bench_function("session_load_only", |b| {
        b.to_async(&rt).iter(|| async {
            let dir = tempdir().unwrap();
            let store = LocalFileSessionStore::new(dir.into_path());
            let meta = SessionMeta::default();
            let id = store.create_session(meta).await.unwrap();
            let loaded = store.load_session(&id).await.unwrap();
            black_box(loaded.unwrap().messages.len())
        })
    });
}

// ---------------------------------------------------------------------------
// Benchmark 4: ToolCallRepair 4-round validation
// ---------------------------------------------------------------------------
fn bench_tool_call_repair(c: &mut Criterion) {
    use carpai_core::tools::tool_call_repair::ToolCallRepair;
    let rt = tokio::runtime::Runtime::new().unwrap();

    c.bench_function("tool_repair_valid_json", |b| {
        b.to_async(&rt).iter(|| async {
            let repairer = ToolCallRepair::new();
            let result = repairer.repair("read_file", r#"{"path": "/tmp/test.txt"}"#).await;
            black_box(result.valid)
        })
    });

    c.bench_function("tool_repair_missing_brace", |b| {
        b.to_async(&rt).iter(|| async {
            let repairer = ToolCallRepair::new();
            let result = repairer.repair("read_file", r#"{"path": "/tmp/test.txt""#).await;
            black_box(result.valid)
        })
    });
}

// ---------------------------------------------------------------------------
// Benchmark 5: CacheAwareContextBuilder stability
// ---------------------------------------------------------------------------
fn bench_cache_stability(c: &mut Criterion) {
    use carpai_core::completion::cache_aware::CacheAwareContextBuilder;

    c.bench_function("prefix_stability_check", |b| {
        b.iter(|| {
            let mut builder = CacheAwareContextBuilder::new(
                "stable system prompt that never changes"
            );
            builder.add_user_message("dynamic content in draft zone");
            builder.build();
            builder.build();
            black_box(builder.stable_prefix_count())
        })
    });
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .sample_size(50)
        .warm_up_time(Duration::from_secs(3))
        .measurement_time(Duration::from_secs(10));
    targets = bench_agent_turn_latency, bench_context_builder,
              bench_session_io, bench_tool_call_repair, bench_cache_stability
);
criterion_main!(benches);
