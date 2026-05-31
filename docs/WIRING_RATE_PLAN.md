# CarpAI 接线率提升计划

> 实事求是，只做真接线。不虚报、不粉饰、不加 #[allow(dead_code)] 掩盖问题。

## 基线：2026-05-31 状态

```
56 个业务模块
├── 14 个已接线 (25%) — agent_loop.rs 调用链可追踪
├──  9 个部分接线 (16%) — 有引用但未达主流程
└── 33 个孤儿 (59%) — 纯声明，零外部调用
```

## 原则

1. **只接真的** — 每个接线必须通过 cargo check 验证编译
2. **不重复造轮子** — 孤儿模块如果有功能重叠，合并而不是两个都接
3. **接线 = 编译验证 + 运行时调用路径可追踪**
4. **不做假** — 不加 #[allow(dead_code)] 来压平警告

---

## Phase 1: 25% → 35%（+6 模块，~80 行代码）

### 接线清单

| # | 模块 | 接线位置 | 行数 | 验证方式 |
|---|------|---------|:--:|---------|
| 1 | `agent/plan_mode.rs` | agent_loop.rs 3 个入口函数开头：`if plan_mode::is_plan_mode() { restrict_tools() }` | 8 | cargo check |
| 2 | `agent/permission_mode.rs` | agent_loop.rs 工具调用前：`permission_mode::PermissionEngine::check()` | 12 | cargo check |
| 3 | `agent/skill_system.rs` | agent_loop.rs system prompt 构建：`SkillRegistry::global().find_relevant()` | 10 | cargo check |
| 4 | `agent/streaming.rs` | agent_loop.rs completion 调用：`StreamingCompletionEngine::stream()` | 8 | cargo check |
| 5 | `agent/quality_gate.rs` | agent_loop.rs 文件修改后：`QualityGatePipeline::run(&modified_files)` | 15 | cargo check |
| 6 | `agent/self_correct.rs` | agent_loop.rs 编译失败时：`SelfCorrectionLoop::new(3).fix(&errors)` | 12 | cargo check |

### 具体改法

```
agent_loop.rs — 在每个入口函数中增加：

execute_agent_turn():
  ├─ [新] plan_mode::is_plan_mode() → 过滤工具列表
  ├─ [新] SkillRegistry::global().find_relevant(user_message) → 注入 system prompt
  ├─ [已有] ReasoningEngine + AnalysisEngine + CacheAwareContextBuilder
  ├─ [新] permission_mode::PermissionEngine::check() → 每次工具调用前
  ├─ [已有] GLOBAL_MEMORY_EXTRACTOR + GLOBAL_LEARNER + GLOBAL_AUDITOR
  ├─ [新] if modified_files { QualityGatePipeline::run() }
  └─ [新] if !success { SelfCorrectionLoop::fix() }
```

### 验收标准

- `cargo check -p carpai-core` 0 error
- 6 个新模块全部出现在 agent_loop.rs 的调用链中
- 状态：14 → 20 已接线（35.7%）

---

## Phase 2: 35% → 65%（+16 模块，~200 行代码）

### 策略：补齐 AnalysisEngine 管线 + 接通 Refactoring 引擎

当前 AnalysisEngine 已经接了 6/15 个 analysis 子模块。Phase 2 把剩下 9 个中的 6 个接进去。

### 接线清单

| # | 模块 | 接线位置 | 说明 |
|---|------|---------|------|
| 7 | `analysis/classifier.rs` | engine.rs：`Self::classify()` 方法 | 代码分类（已有 struct，补调用） |
| 8 | `analysis/context_pruner.rs` | engine.rs：上下文裁剪 | Agent turn 前裁剪冗余历史 |
| 9 | `analysis/proactive_context.rs` | engine.rs：主动上下文预测 | 预加载相关文件 |
| 10 | `analysis/rrf_fusion.rs` | engine.rs：搜索结果融合 | 多路搜索结果 RRF 融合 |
| 11 | `analysis/lsp_feedback.rs` | engine.rs：LSP 诊断注入 | 编译错误反馈到模型上下文 |
| 12 | `analysis/security_scanner.rs` | engine.rs：安全检查 | 文件修改后扫描密钥泄露 |
| 13 | `refactoring/spec_tracker.rs` | agent_loop.rs：SDD 规约 | 重构前检查规约合规 |
| 14 | `refactoring/hash_anchor.rs` | agent_loop.rs：内容寻址 | 修改前后 SHA256 锚定 |
| 15 | `memory/hierarchical.rs` | 替换 LocalMemoryBackend | 短/长期记忆分层 |
| 16 | `memory/knowledge_graph.rs` | engine.rs：知识图谱 | 代码关系图检索 |
| 17 | `agent/issue_driven.rs` | agent_loop.rs 自主模式入口 | Issue → 代码变更闭环 |
| 18 | `agent/parallel_coordinator.rs` | issue_driven 内部 | 多文件并行修改 |
| 19 | `refactoring/compilation.rs` | quality_gate 内部 | 编译验证门 |
| 20 | `refactoring/delivery_pipeline.rs` | quality_gate 内部 | 交付管道 |
| 21 | `refactoring/verify_pipeline.rs` | quality_gate 内部 | 验证管道 |
| 22 | `refactoring/diff_engine.rs` | quality_gate 内部 | Diff 检查 |

### 验收标准

- 22 → 36 已接线（64.3%）
- 所有 analysis/ 子模块（除 browser_test/e2e_acceptance）接入 engine.rs
- quality_gate 串联 5 道门：compile → test → lint → security → verify
- issue_driven + parallel_coordinator 形成自主模式最小闭环

---

## Phase 3: 65% → 99%（+19 模块，~300 行代码）

### 策略：补齐余下的 memory/tools/agent 模块 + 验收测试

### 接线清单

| # | 模块 | 接线位置 | 说明 |
|---|------|---------|------|
| 23 | `agent/runtime.rs` | agent_loop 自主模式 | AutonomousAgent 替代硬编码循环 |
| 24 | `agent/sub_agents.rs` | parallel_coordinator 内部 | SubAgentPool 真正调度 |
| 25 | `agent/async_engine.rs` | agent_loop 后台 | 后台任务队列（索引更新等） |
| 26 | `agent/concurrency_integration.rs` | sub_agents 内部 | 并发控制 |
| 27 | `agent/cross_file_repair.rs` | self_correct 内部 | 跨文件修复 |
| 28 | `agent/skill_optimizer.rs` | agent_loop 每 N 轮 | 技能文本进化 |
| 29 | `agent/task/decomposer.rs` | issue_driven 内部 | 任务分解 |
| 30 | `agent/task/planner.rs` | issue_driven 内部 | 任务规划 |
| 31 | `agent/task/scheduler.rs` | parallel_coordinator 内部 | 任务调度 |
| 32 | `agent/task/manager.rs` | parallel_coordinator 内部 | 任务管理 |
| 33 | `agent/task/verifier.rs` | quality_gate 内部 | 任务验证 |
| 34 | `agent/task/ultraplan.rs` | planner 内部 | 超长计划 |
| 35 | `memory/advanced.rs` | hierarchical 实现 | 高级记忆操作 |
| 36 | `memory/agent.rs` | agent_loop 记忆工具 | Agent 主动使用记忆 |
| 37 | `memory/compaction.rs` | hierarchical 内部 | 记忆压缩 |
| 38 | `memory/log.rs` | agent_loop 审计 | 记忆日志 |
| 39 | `memory/prompt.rs` | agent_loop system prompt | 记忆提示构建 |
| 40 | `memory/protocol.rs` | 内部类型 | 协议定义（类型级，可保留孤立） |
| 41 | `analysis/browser_test.rs` | quality_gate E2E | 浏览器验收测试 |
| 42 | `analysis/e2e_acceptance.rs` | quality_gate E2E | 全栈验收测试 |
| 43 | `refactoring/streaming_preview.rs` | streaming 内部 | 流式预览 |
| 44 | `memory/knowledge.rs` | knowledge_graph 内部 | 知识库 |
| 45 | `memory/knowledge_agents.rs` | knowledge_graph 内部 | 知识代理 |
| 46 | `memory/semantic.rs` | semantic_memory 内部 | 语义类型（类型级） |
| 47 | `memory/types.rs` | 所有 memory 模块 | 通用类型（类型级） |
| 48-56 | 其余纯类型/配置模块 | 随引用自然接入 | 内联类型定义 |

### 验收标准

- 55/56 已接线（98.2%），仅 protocol.rs/types.rs 等纯类型模块可保留孤立
- `cargo test -p carpai-core` 全量通过
- 自主模式：issue_driven → task_decomposer → parallel_coordinator → quality_gate → delivery_pipeline 全链路可运行
- 每个接入点都有编译验证

---

## 执行顺序与依赖

```
Phase 1 (今天)
  plan_mode → permission_mode → skill_system → streaming
      ↓
  quality_gate → self_correct
  （这 6 个无相互依赖，可并行接线）

Phase 2 (明天)
  补齐 AnalysisEngine 管线（classifier → context_pruner → proactive_context → rrf_fusion → lsp_feedback → security_scanner）
      ↓
  接通 Refactoring 引擎（spec_tracker → hash_anchor → compilation → verify_pipeline → delivery_pipeline → diff_engine）
      ↓
  memory 分层（hierarchical → knowledge_graph）
      ↓
  自主模式骨架（issue_driven → parallel_coordinator）

Phase 3 (后天起)
  agent/ 余下模块 + memory/ 余下模块 + E2E 验收
```

## 不接的模块（明确排除）

| 模块 | 原因 |
|------|------|
| `memory/protocol.rs` | 纯 trait 定义，作为类型层保留 |
| `memory/types.rs` | 同上 |
| `memory/semantic.rs` | 被 semantic_memory.rs 替代（功能重叠，合并而非两个都接） |

## 实事求是检查点

每完成一个 Phase：
1. `cargo check` 0 error
2. 统计 agent_loop.rs 中的 `use` 和调用行数
3. 更新此文档的接线率数字
4. 不虚报 — 如果编译不过就是没过
