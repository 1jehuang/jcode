//! Cache Wiring 集成测试
//!
//! 验证 P1-P4 缓存接线在所有 Agent 调用路径上正确工作。
//! 运行: cargo test --test cache_wiring_integration -- --nocapture

use std::time::Instant;

/// 模拟 SplitSystemPrompt
struct MockSplitPrompt {
    static_part: String,
    dynamic_part: String,
}

#[tokio::test]
async fn test_cache_wiring_pre_post_call_flow() {
    // 验证 CacheWiring 单例在首次访问时自动初始化
    carpai::cache_wiring::init();
    assert!(carpai::cache_wiring::is_initialized());

    let cw = carpai::cache_wiring::global();
    assert_eq!(cw.status(), carpai::cache_wiring::WiringStatus::Warming);

    // 模拟一次完整的 LLM 调用前/后流程
    let prompt = MockSplitPrompt {
        static_part: "You are a helpful AI assistant. Tools: read, write, execute.".into(),
        dynamic_part: "Fix the bug in main.rs".into(),
    };

    let token_est = (prompt.static_part.len() / 4) as u32;

    // pre_llm_call: Phase 1 (lock prefix) + Phase 2 (TTL check) + Phase 3+4 (hot path/prefetch)
    let start = Instant::now();
    let hash = cw.pre_llm_call(&prompt.static_part, &prompt.dynamic_part, token_est).await;
    let pre_duration = start.elapsed();

    assert_ne!(hash, 0, "Prefix hash should be non-zero");
    assert!(
        pre_duration.as_millis() < 50,
        "pre_llm_call should complete in <50ms, took {}ms",
        pre_duration.as_millis()
    );

    // 模拟 API 调用延迟
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    // post_llm_call: record stats for all phases
    let full_prompt = format!("{}{}", prompt.static_part, prompt.dynamic_part);
    let start2 = Instant::now();
    cw.post_llm_call(
        hash,
        &full_prompt,
        carpai::performance_advanced::cache_optimizer::CacheHitLevel::Miss,
        500.0,  // 500ms API latency
        0,      // 0 tokens saved (first call = miss)
    )
    .await;
    let post_duration = start2.elapsed();

    assert!(
        post_duration.as_millis() < 50,
        "post_llm_call should complete in <50ms, took {}ms",
        post_duration.as_millis()
    );

    // 验证统计已更新
    let hit_rate = cw.get_hit_rate().await;
    assert_eq!(hit_rate, 0.0, "First call should have 0% hit rate (all misses)");
}

#[tokio::test]
async fn test_cache_wiring_hot_path_detection() {
    carpai::cache_wiring::init();
    let cw = carpai::cache_wiring::global();

    // Phase 3: 验证热点路径检测 (≥5次访问标记为热点)
    let prompt = MockSplitPrompt {
        static_part: "System prompt for testing hot paths".into(),
        dynamic_part: "task: refactor module A".into(),
    };

    // Simulate 6 calls (超过 threshold=5)
    for i in 0..6 {
        let dynamic = format!("task: refactor module {}", ('A' as u8 + i as u8) as char);
        let hash = cw.pre_llm_call(&prompt.static_part, &dynamic, 50).await;
        let full = format!("{}{}", prompt.static_part, dynamic);
        cw.post_llm_call(
            hash,
            &full,
            carpai::performance_advanced::cache_optimizer::CacheHitLevel::Miss,
            200.0,
            0,
        )
        .await;
    }

    // 验证统计
    let stats = cw.get_detailed_stats().await;
    assert_eq!(stats.total_requests, 6);
    // 热点路径数应该 > 0（因为 6 次不同路径均 ≥5 次访问）
    assert!(stats.hot_paths_identified > 0,
        "Expected hot paths > 0, got {}", stats.hot_paths_identified);
}

#[tokio::test]
async fn test_cache_wiring_multiple_turns() {
    carpai::cache_wiring::init();
    let cw = carpai::cache_wiring::global();

    // 模拟多轮对话
    let static_prefix = "You are a helpful coding assistant. Use tools: bash, read, write, search.";
    let turns = vec![
        "read src/main.rs",
        "fix the compilation error",
        "write test for the fix",
        "run the tests",
        "commit the changes",
    ];

    for (i, turn) in turns.iter().enumerate() {
        let hash = cw.pre_llm_call(static_prefix, turn, 30).await;
        let full = format!("{}{}", static_prefix, turn);
        let hit_level = if i == 0 {
            carpai::performance_advanced::cache_optimizer::CacheHitLevel::Miss
        } else {
            // 后续轮次前缀命中
            carpai::performance_advanced::cache_optimizer::CacheHitLevel::L1
        };
        cw.post_llm_call(hash, &full, hit_level, 300.0, 50).await;
    }

    let stats = cw.get_detailed_stats().await;
    assert_eq!(stats.total_requests, 5);
    assert_eq!(stats.l1_hits, 4); // 4 hits after first miss
    assert_eq!(stats.cache_hits, 4);
    assert_eq!(stats.cache_misses, 1);

    // 5 轮对话: 4/5 = 80% 命中率
    let expected = 4.0 / 5.0;
    let actual = stats.hit_rate;
    assert!(
        (actual - expected).abs() < 0.001,
        "Expected hit rate {}, got {}", expected, actual
    );
}

#[tokio::test]
async fn test_cache_wiring_status_transitions() {
    carpai::cache_wiring::init();
    let cw = carpai::cache_wiring::global();

    // 初始状态: Warming (<60秒)
    assert_eq!(cw.status(), carpai::cache_wiring::WiringStatus::Warming);

    // Active 状态需要 60 秒 — 只在长时间运行后验证
    // 这里只验证状态不会 panic
    let _ = cw.status();
}

#[tokio::test]
async fn test_cache_wiring_recommendations() {
    carpai::cache_wiring::init();
    let cw = carpai::cache_wiring::global();

    // 初始状态，命中率 0% → 应该看到优化建议
    let recs = cw.get_recommendations().await;
    assert!(!recs.is_empty(), "Should get recommendations when hit rate < 90%");

    // 至少有一条关于命中率低的警告
    let has_hit_rate_warning = recs.iter().any(|r| r.contains("命中率"));
    assert!(has_hit_rate_warning, "Should warn about low hit rate");
}

#[tokio::test]
async fn test_cache_wiring_static_prefix_consistency() {
    carpai::cache_wiring::init();
    let cw = carpai::cache_wiring::global();

    let prefix = "static system instructions that never change across turns";
    let hash = cw.lock_static_prefix(prefix, 10).await.unwrap();

    // 立即检查应有效
    assert!(cw.is_prefix_valid(hash).await);

    // 再次用相同前缀调用应保持有效
    let hash2 = cw.lock_static_prefix(prefix, 10).await.unwrap();
    assert!(cw.is_prefix_valid(hash2).await);
}
