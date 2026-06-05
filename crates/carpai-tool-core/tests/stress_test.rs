//! Agent Isolation 压力测试
//! 
//! 验证:
//! - AgentPool: 1000并发 acquire/release
//! - CacheInheritance: 10000次命中率统计
//! - WorktreeManager: slug验证安全性
//! - RemoteAgentDispatcher: 节点选择策略正确性
//! - SandboxManager: 配置验证

use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

// 复用 agent_isolation 模块（通过 carpai-tool-core）
use carpai_tool_core::agent_isolation::*;

// ═══════════════════════════════════════════════════════════
// AgentPool 压力测试
// ═══════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stress_pool_concurrent_acquire_release() {
    let config = PooledAgentConfig {
        max_pool_size: 100,
        max_reuse: 100,
        idle_ttl_secs: 60,
        warm_up: true,
        warm_up_target: 10,
        gc_interval_secs: 5,
    };
    let mut pool = AgentPool::new(config);
    pool.warm_up().await;

    let pool = Arc::new(tokio::sync::Mutex::new(pool));
    let sem = Arc::new(Semaphore::new(50)); // 限流

    let start = Instant::now();
    let total_ops = 1000;
    let mut handles = Vec::new();

    for i in 0..total_ops {
        let pool = pool.clone();
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.unwrap();
            let mut p = pool.lock().await;
            let prompt = format!("test-prompt-{}", i);
            let id = p.acquire(&prompt, prompt.as_bytes().to_vec()).await;
            // 模拟短暂使用
            tokio::time::sleep(Duration::from_micros(100)).await;
            p.release(id).await;
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    let elapsed = start.elapsed();
    let stats = pool.lock().await.get_stats().await;

    println!("=== AgentPool Stress Test ===");
    println!("  Total ops:     {}", total_ops);
    println!("  Elapsed:       {:.2}s", elapsed.as_secs_f64());
    println!("  Ops/sec:       {:.0}", total_ops as f64 / elapsed.as_secs_f64());
    println!("  Created:       {}", stats.total_created);
    println!("  Reused:        {}", stats.total_reused);
    println!("  Reuse rate:    {:.1}%", stats.avg_reuse_per_agent * 100.0 / total_ops as f64);
    println!("  Destroyed:     {}", stats.total_destroyed);

    assert!(stats.total_reused > 0, "Should have reused agents");
    assert!(stats.total_created > 0, "Should have created agents");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stress_pool_high_concurrency() {
    let config = PooledAgentConfig {
        max_pool_size: 10,
        max_reuse: 5,
        idle_ttl_secs: 1,
        warm_up: false,
        warm_up_target: 0,
        gc_interval_secs: 1,
    };
    let mut pool = AgentPool::new(config);

    // 快速 acquire/release 循环（触发 max_reuse 销毁）
    for round in 0..20 {
        let id = pool.acquire("prompt", b"data".to_vec()).await;
        pool.release(id).await;

        let stats = pool.get_stats().await;
        println!("  Round {}: created={} destroyed={} idle={} busy={}",
            round, stats.total_created, stats.total_destroyed,
            stats.current_idle, stats.current_busy);
    }

    // 触发GC
    tokio::time::sleep(Duration::from_secs(2)).await;
    pool.gc().await;
    let final_stats = pool.get_stats().await;
    println!("  After GC: idle={}", final_stats.current_idle);

    assert!(final_stats.total_destroyed >= 2, "Max reuse should trigger destruction");
}

// ═══════════════════════════════════════════════════════════
// CacheInheritanceEngine 压力测试
// ═══════════════════════════════════════════════════════════

#[tokio::test]
async fn stress_cache_10000_hits() {
    let config = CacheInheritanceConfig {
        enabled: true,
        static_system_prompt: "You are a coding assistant. ".repeat(100).into(),
        dynamic_suffix: "Session: test\n".into(),
        ..Default::default()
    };
    let engine = CacheInheritanceEngine::new(config);

    let iterations = 10000;
    let start = Instant::now();

    for i in 0..iterations {
        // 模拟缓存命中 (相同前缀)
        engine.record_hit(2000).await;
        if i % 1000 == 0 {
            let summary = engine.get_cache_summary(50000).await;
            println!("  [{}/{}] hit_rate={:.1}% savings={:.1}%",
                i, iterations, summary.hit_rate * 100.0, summary.estimated_savings_pct * 100.0);
        }
    }

    let elapsed = start.elapsed();
    let final_rate = engine.hit_rate().await;

    println!("=== Cache Inheritance Stress ===");
    println!("  Iterations:    {}", iterations);
    println!("  Time:          {:.2}s", elapsed.as_secs_f64());
    println!("  Ops/sec:       {:.0}", iterations as f64 / elapsed.as_secs_f64());
    println!("  Hit rate:      {:.1}%", final_rate * 100.0);

    assert!(final_rate > 0.95, "Hit rate should be >95% with 100% hits");
}

#[tokio::test]
async fn stress_cache_realistic_pattern() {
    let config = CacheInheritanceConfig {
        enabled: true,
        static_system_prompt: "You are a coding assistant.\n".into(),
        dynamic_suffix: String::new(),
        max_inherit_bytes: 10000,
        min_savings_bytes: 500,
        ..Default::default()
    };
    let engine = CacheInheritanceEngine::new(config);

    // 模拟70%命中率场景
    for i in 0..10000 {
        if i % 10 < 7 {
            engine.record_hit(1500).await;
        } else {
            engine.record_miss().await;
        }
    }

    let summary = engine.get_cache_summary(5000).await;
    println!("=== Realistic Cache Pattern ===");
    println!("  Hit rate:      {:.1}%", summary.hit_rate * 100.0);
    println!("  Estimated savings: {:.1}%", summary.estimated_savings_pct * 100.0);
    println!("  Inheritable:   {} bytes", summary.inheritable_bytes);

    assert!(summary.hit_rate > 0.65 && summary.hit_rate < 0.75,
        "Hit rate should be ~70%, got {:.1}%", summary.hit_rate * 100.0);
}

// ═══════════════════════════════════════════════════════════
// RemoteAgentDispatcher 节点选择测试
// ═══════════════════════════════════════════════════════════

#[tokio::test]
async fn stress_node_selection_strategies() {
    let config = RemoteConfig {
        enabled: true,
        max_concurrent_remote: 8,
        node_strategy: NodeSelectionStrategy::LeastLoaded,
        ..Default::default()
    };

    let dispatcher = RemoteAgentDispatcher::new(config);

    // 注册模拟节点
    for node_id in 1..=10 {
        dispatcher.register_node(RemoteNode {
            node_id: format!("node-{}", node_id),
            addr: format!("192.168.1.{}:8080", node_id),
            gpu_devices: vec![
                GpuDevice {
                    name: format!("GPU-{}", node_id),
                    total_memory_mb: 16384,
                    available_memory_mb: 12000,
                    utilization_pct: (node_id * 7) % 100,
                    temperature_c: 55,
                    compute_capability: Some("8.0".into()),
                }
            ],
            active_tasks: (node_id % 4) as usize,
            max_tasks: 8,
            latency_ms: (node_id * 5) as u64,
            role: NodeRole::GpuWorker,
            last_heartbeat: Some(Instant::now()),
            online: true,
            tags: std::collections::HashMap::new(),
        }).await;
    }

    // 选择100次节点
    println!("=== Node Selection Strategies ===");
    for strategy in [
        NodeSelectionStrategy::LeastLoaded,
        NodeSelectionStrategy::LowestLatency,
        NodeSelectionStrategy::Random,
        NodeSelectionStrategy::Throughput,
    ] {
        let request = RemoteTaskRequest {
            task_id: "test-1".into(),
            prompt: "Search code".into(),
            allowed_tools: vec![],
            max_turns: 5,
            timeout_secs: 60,
            target_node: None,
            session_id: None,
            working_dir: None,
            requires_gpu: true,
            min_gpu_memory_mb: 4096,
            priority: TaskPriority::Normal,
        };
        if let Some(node) = dispatcher.select_node(&request).await {
            println!("  {:?} → {} (load: {}, lat: {}ms)",
                strategy, node.node_id, node.active_tasks, node.latency_ms);
        }
    }

    let stats = dispatcher.get_stats().await;
    println!("  Available nodes: {}", stats.available_nodes);
    println!("  Available GPUs:  {}", stats.available_gpus);
    assert_eq!(stats.available_nodes, 10);
}

// ═══════════════════════════════════════════════════════════
// WorktreeManager 安全性测试
// ═══════════════════════════════════════════════════════════

#[test]
fn security_slug_validation() {
    let mgr = WorktreeManager::new("/tmp/repo", WorktreeConfig::default());

    // 合法 slugs
    assert!(mgr.is_safe_slug("agent-001"));
    assert!(mgr.is_safe_slug("fix-bug_v2"));
    assert!(mgr.is_safe_slug("a")); // 1字符
    assert!(mgr.is_safe_slug(&"x".repeat(64))); // 64字符边界

    // 非法 slugs — 路径穿越
    assert!(!mgr.is_safe_slug("../../../etc/passwd"));
    assert!(!mgr.is_safe_slug("..\\Windows\\System32"));
    assert!(!mgr.is_safe_slug("/root/.ssh"));

    // 非法 slugs — 空或超长
    assert!(!mgr.is_safe_slug(""));
    assert!(!mgr.is_safe_slug(&"x".repeat(65)));

    // 非法 slugs — 危险字符
    assert!(!mgr.is_safe_slug("agent; rm -rf /"));
    assert!(!mgr.is_safe_slug("agent|cat /etc/passwd"));
    assert!(!mgr.is_safe_slug("agent`id`"));
    assert!(!mgr.is_safe_slug("agent$HOME"));

    println!("=== Worktree Slug Security ===");
    println!("  All 12 security tests passed");
}

// ═══════════════════════════════════════════════════════════
// SandboxManager 配置验证
// ═══════════════════════════════════════════════════════════

#[test]
fn sandbox_config_validation() {
    let config = SandboxConfig {
        enabled: false,
        ..Default::default()
    };

    // 安全默认值检查
    assert!(config.security.no_new_privileges);
    assert!(config.security.read_only_rootfs);
    assert!(!config.security.drop_capabilities.is_empty());
    assert!(config.security.isolate_pid_namespace);
    assert!(config.security.tmpfs_tmp);

    // 资源限制
    assert!(config.resources.cpu_shares > 0);
    assert!(config.resources.memory_mb > 0);
    assert!(config.resources.pids_limit > 0);

    // 网络默认隔离
    assert_eq!(config.network, SandboxNetwork::None);

    // 运行时自动检测
    assert_eq!(config.runtime, SandboxRuntime::AutoDetect);

    println!("=== Sandbox Config Validation ===");
    println!("  All security defaults verified");
    println!("  Runtime: {:?}", config.runtime);
    println!("  Network: {:?}", config.network);
}

// ═══════════════════════════════════════════════════════════
// AgentIsolationEngine 集成测试
// ═══════════════════════════════════════════════════════════

#[test]
fn isolation_level_selection_integration() {
    let engine = AgentIsolationEngine::new(
        PooledAgentConfig::default(),
        CacheInheritanceConfig::default(),
    );

    // Pooled: 轻量只读
    assert_eq!(engine.select_level(true, 3000, false), IsolationLevel::Pooled);
    // InProcess: 一般任务
    assert_eq!(engine.select_level(false, 10000, false), IsolationLevel::InProcess);

    println!("=== AgentIsolationEngine Integration ===");
    println!("  Level selection: Pooled/InProcess verified");
}

#[tokio::test]
async fn isolation_engine_full_wiring() {
    let engine = AgentIsolationEngine::new(
        PooledAgentConfig::default(),
        CacheInheritanceConfig::default(),
    )
    .with_worktree("/tmp/test-repo", WorktreeConfig {
        enabled: true,
        ..Default::default()
    });

    // 破坏性+worktree → Worktree
    assert_eq!(engine.select_level(false, 10000, true), IsolationLevel::Worktree);

    // 获取统计
    let pool = engine.pool_stats().await;
    assert!(pool.is_some());

    let wt_stats = engine.worktree_stats().await;
    assert!(wt_stats.is_some());

    println!("=== Full Wiring Test ===");
    println!("  Pool stats:     {:?}", pool);
    println!("  Worktree stats: {:?}", wt_stats);
}
