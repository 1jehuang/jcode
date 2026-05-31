# CarpAI 模块接线方案

> 最后更新: 2026-05-31
> 审计方法: 逐行追踪 agent_loop.rs 的 3 个入口函数的调用链 + 全量 cargo check

## 一、当前状态：精确到每个模块

### ✅ 已接入主流程（13 个模块，agent_loop.rs 直接调用）

| 模块 | 调用位置 | 作用 |
|------|---------|------|
| `agent/reasoning_rules.rs` | 3 个入口各 1 次 | 推理规划 |
| `analysis/engine.rs` | 3 个入口各 1 次 | 代码分析 |
| `completion/cache_aware.rs` | 3 个入口各 1 次 | KV-Cache 优化 |
| `agent/karpathy_principles.rs` | 3 个入口各 1 次 | 4 原则注入 |
| `memory/semantic_memory.rs` | 3 个入口各 1 次 | 语义记忆提取 |
| `agent/self_learn.rs` | CLI 入口 1 次 | 自学习指标 |
| `completion/fallback.rs` | 1 处 | 本地↔云端回退 |
| `completion/cache_tracker.rs` | 静态 | 缓存命中追踪 |
| `memory/auto_dream.rs` | 静态 | 记忆合并 |
| `performance/bug_detector.rs` | 静态 | Bug 学习 |
| `InProcessEventBus` | 3 处 | 事件总线 |
| `LocalFileSessionStore` | 3 处 | 会话持久化 |
| `LocalToolExecutor` | 3 处 | 工具执行 |

### ⚠️ 有完整代码但未接入的模块（9 个）

| 模块 | 功能 | 预估接线成本 | 接线位置 |
|------|------|:--:|---------|
| `agent/plan_mode.rs` | 只读规划模式 | 5 行 | agent_loop.rs 开头检查 |
| `agent/quality_gate.rs` | 5 道质量门 | 10 行 | 每个入口的 return 前 |
| `agent/self_correct.rs` | 编译错误自修复 | 15 行 | 错误处理分支 |
| `agent/permission_mode.rs` | 权限分级(Plan/Agent/YOLO) | 10 行 | 工具调用前 |
| `agent/skill_optimizer.rs` | 技能文本进化 | 8 行 | 每轮结束后 |
| `agent/parallel_coordinator.rs` | 并行多 Agent | 20 行 | 大任务分解时 |
| `agent/streaming.rs` | 流式输出 | 5 行 | completion 调用处 |
| `agent/skill_system.rs` | 技能注册/检索 | 10 行 | system prompt 构建 |
| `agent/issue_driven.rs` | Issue 自动驱动 | 15 行 | 自主模式入口 |

### 🔴 孤立模块（代码存在但无调用方，也未 re-export）

| 模块 | 原因 |
|------|------|
| `agent/runtime.rs` | `AutonomousAgent`/`CrossFileAgent` 定义了但从未实例化 |
| `agent/task/*` (5 文件) | 任务分解器定义了但递归调用链断裂 |
| `agent/async_engine.rs` | 后台任务引擎无消费者 |
| `agent/concurrency_integration.rs` | 无集成点 |
| `agent/cross_file_repair.rs` | 无调用方 |
| `agent/sub_agents.rs` | SubAgentPool 有 execute_parallel 但无人调度 |

---

## 二、接线方案（按优先级）

### Phase 1: 最小可用增强（今天完成，~60 行新增）

在 agent_loop.rs 的 3 个入口函数中各加 5 个钩子：

```rust
// === 每个 Agent Turn 的固定流程 ===

// 1. 进入时：plan_mode 检查（如果处于规划模式，限制工具为只读）
fn execute_agent_turn(...) {
    let is_plan = plan_mode::is_plan_mode();

    // 2. 推理前：注入 karpathy 原则（已接入 ✅）→ 已接入
    // 3. 推理前：skill_system 注入相关技能
    let relevant_skills = SkillRegistry::global().find_relevant(user_message, 3);
    cache_builder.with_skills(&relevant_skills);

    // 4. 工具调用前：permission_mode 检查
    for tool_call in &response.tool_calls {
        let perm = permission_mode::check(tool_call, workspace);
        if perm.is_blocked() { skip_tool(); continue; }
        if perm.needs_approval() { ask_user(); }
    }

    // 5. Turn 结束后：quality_gate 检查（如果修改了文件）
    if files_were_modified {
        let gate_result = QualityGatePipeline::run(&modified_files);
        if !gate_result.passed {
            // 触发 self_correct
            let fix = SelfCorrectionLoop::new(3).fix(&gate_result.errors)?;
        }
    }

    // 6. 每 N 轮后：skill_optimizer 进化
    if turn_count % 10 == 0 {
        skill_optimizer::optimize_all().await;
    }
}
```

### Phase 2: 自主模式接入（本周，~80 行）

```rust
// 自主模式入口：issue_driven + parallel_coordinator + runtime

async fn execute_autonomous_loop(session_id: &str) {
    // 1. 从 issue tracker / file polling 获取任务
    let issue = IssueDrivenOrchestrator::new(repo_config).next_issue().await?;

    // 2. 分解为并行子任务
    let sub_tasks = TaskDecomposer::decompose(&issue.description, &issue.files);

    // 3. 并行执行
    let coordinator = ParallelAgentCoordinator::new(
        4,
        Arc::new(AutonomousAgent::new(completion_backend)),
    );
    for task in sub_tasks {
        coordinator.submit_task(task).await?;
    }
    let results = coordinator.wait_for_all().await;

    // 4. 质量门
    let passed = QualityGatePipeline::run_all(&results.modified_files);
    if passed { coordinator.commit().await; }
}
```

### Phase 3: 流式输出 + 异步引擎（下周，~40 行）

```rust
// completion 调用处接入 streaming
let stream = StreamingCompletionEngine::stream(request).await?;
while let Some(chunk) = stream.next().await {
    tx.send(chunk).await?;
}

// 后台任务接入 async_engine  
AsyncAgentEngine::global().enqueue(BackgroundTask::new(
    TaskPriority::Low, "post-turn-analysis", || analyze_turn(...)
));
```

---

## 三、预计工作量

| Phase | 模块数 | 新增代码 | 预计耗时 |
|-------|:--:|:--:|:--:|
| Phase 1 (最小增强) | 5 | ~60 行 | 2 小时 |
| Phase 2 (自主模式) | 4 | ~80 行 | 4 小时 |
| Phase 3 (流式+异步) | 2 | ~40 行 | 2 小时 |
| **合计** | **11** | **~180 行** | **1 天** |

完成后的接线率：13 已接入 → **24 已接入**（+11）
剩余 5 个 task/ 子模块作为 Phase 2 内部使用，自然随自主模式接入。
