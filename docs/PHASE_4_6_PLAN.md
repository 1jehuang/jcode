# Phase 4-6: 64.3% → 99% 接线计划

> 实事求是：剩余 20 个模块按依赖关系分类，不要为了数字而接线。

## 剩余模块分类

### 类型/协议模块（4 个，无需单独接线）
这些是类型定义层，被其他模块 import 使用。它们天然"已接入"。

| 模块 | 用途 | 使用者 |
|------|------|--------|
| `memory/protocol.rs` | 记忆协议 trait | hierarchical 内部引用 |
| `memory/semantic.rs` | 语义记忆类型 | semantic_memory 内部引用 |
| `memory/types.rs` | 通用记忆类型 | 全部 memory/ 模块 |
| `agent/streaming.rs` | PongSender trait | 基础设施已就绪 |

### 内部依赖模块（4 个，随父模块自动接入）
这些被已接线模块内部使用，不需要额外接线点。

| 模块 | 被谁使用 | 说明 |
|------|---------|------|
| `memory/knowledge.rs` | knowledge_graph | 知识库实现 |
| `memory/knowledge_agents.rs` | knowledge | 知识代理 |
| `memory/advanced.rs` | hierarchical | 高级记忆操作 |
| `agent/concurrency_integration.rs` | sub_agents/parallel_coordinator | 并发控制 |

### 需要主动接线的模块（12 个）

| # | 模块 | 阶段 | 接线位置 | 行数 |
|---|------|:--:|------|:--:|
| 1 | `refactoring/spec_tracker.rs` | P4 | agent_loop 重构入口 | 15 |
| 2 | `refactoring/hash_anchor.rs` | P4 | spec_tracker 内部 | 5 |
| 3 | `refactoring/verify_pipeline.rs` | P4 | delivery_pipeline 内部 | 5 |
| 4 | `refactoring/diff_engine.rs` | P4 | delivery_pipeline 内部 | 5 |
| 5 | `agent/async_engine.rs` | P5 | agent_loop 后台任务 | 12 |
| 6 | `agent/cross_file_repair.rs` | P5 | self_correct 内部 | 8 |
| 7 | `memory/compaction.rs` | P5 | hierarchical 内部 | 5 |
| 8 | `memory/agent.rs` | P5 | agent_loop 记忆工具 | 10 |
| 9 | `refactoring/diff_integration.rs` | P5 | diff_engine 内部 | 3 |
| 10 | `refactoring/streaming_preview.rs` | P5 | streaming 内部 | 5 |
| 11 | `memory/log.rs` | P6 | agent_loop 审计 | 5 |
| 12 | `memory/prompt.rs` | P6 | agent_loop system prompt | 5 |

---

## Phase 4: 64.3% → 75%（+4 模块，~30 行）

### SpecTracker 接线
在 agent_loop 中加一个 `spec_tracked_refactor()` 函数：
```
spec_tracker::SpecTracker::new() → create_proposal() → verify()
→ hash_anchor::HashAnchoredEditor::apply_edit() → verify_pipeline
```

### 接线位置
- `agent_loop.rs`: 新函数 `execute_spec_driven_refactor(title, from, to, files)`
- `spec_tracker` 串联 `hash_anchor` 做 SHA256 内容寻址编辑
- `verify_pipeline` 接入 `delivery_pipeline` 内部
- `diff_engine` 接入 `delivery_pipeline` 内部做 diff 检查

---

## Phase 5: 75% → 89%（+8 模块，~53 行）

### async_engine 接线
CLI agent turn 结束后提交后台任务：
```
GLOBAL_ASYNC_ENGINE.submit("post-turn-analysis", TaskPriority::Low).await;
```

### cross_file_repair 接线
self_correct 引擎中，跨文件错误时调用：
```
CrossFileRepairEngine::repair_cross_file_errors(&errors).await
```

### 其他模块
- `compaction` → hierarchical 内部在 consolidate_if_needed 时调用
- `agent` → agent_loop 新增记忆工具
- `diff_integration` → diff_engine 初始化时注册
- `streaming_preview` → streaming 流式输出时管道接入

---

## Phase 6: 89% → 99%（+2 模块，~10 行）

- `log` → agent_loop 每轮记录记忆操作日志
- `prompt` → system prompt 构建时注入记忆提示

---

## 最终状态

```
Phase 4: 36 → 40/56 (71.4%)
Phase 5: 40 → 48/56 (85.7%)
Phase 6: 48 → 55/56 (98.2%)

剩余 1 个未接线: memory/protocol.rs（纯 trait 定义，不需要运行时接线）
```

### 不接线的模块说明

| 模块 | 原因 |
|------|------|
| `memory/protocol.rs` | 纯 trait 定义层，被其他模块 import 使用。不存在"接线"概念。 |

### 验收标准

每个 Phase 完成后:
1. `cargo check -p carpai-core` 0 error
2. 新增调用链可追踪（import → 实例化 → 方法调用）
3. 不加 `#[allow(dead_code)]` 掩盖问题
