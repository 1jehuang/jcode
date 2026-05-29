# CarpAI 修复与推进计划

> 最后更新: 2026-05-28 19:15
> 基于 SERVER_ARCHITECTURE_V4.md | SOLO_TURBO_TASK_LIST.md

---

## ✅ 已完成

### Phase 0.5 — 编译修复
- [x] 修复 `crates/carpai-server/src/app.rs` 的 git 合并冲突标记（**唯一**编译错误）
- [x] 验证 `jcode-swarm-core` ✅ 编译通过，0 错误
- [x] 验证 `carpai-core` ✅ 编译通过，0 错误，23 警告
- [x] 验证 `carpai-server` ⚠️ 修复后待验证

### Phase 1A — 6 个 Local 实现
- [x] `InProcessEventBus` — tokio::broadcast 实现的完整 EventBus
- [x] `LocalFileSessionStore` — JSONL 持久化 + 内存缓存的 SessionStore
- [x] `LocalFileSystem` — 路径沙箱 + `tokio::fs` 的 VirtualFileSystem
- [x] `LocalToolExecutor` — 并发控制 + shell 执行的 ToolExecutor
- [x] `SidecarInferenceBackend` — HTTP 调用本地 LLM 的 InferenceBackend
- [x] `LocalMemoryBackend` — JSONL 持久化 + 内存缓存的 MemoryBackend
- [x] 激活所有模块声明 + re-export

### 系统初始化
- [x] 创建 `crates/jcode-llm/` Cargo.toml + lib.rs
- [x] 更新 `agent_loop.rs` — `build_local_agent_context()` 完整注入

### Phase 1D — 工具+补全（已验证：carpai-core 已就绪）
- [x] `tools/mcp.rs` — 53KB 完整 MCP 实现（已存在）
- [x] `tools/registry.rs` — 47KB 完整 Tool Registry（已存在）
- [x] `tools/slash_command.rs` — 28KB 完整 Slash Command（已存在）
- [x] `completion/engine.rs` — 22KB 完整多 Provider 抽象（已存在）
- [x] `completion/quality.rs` — 28KB 完整 FIM 质量引擎（已存在）
- [x] `completion/fallback.rs` — 10KB 完整自动回退路由器（已存在）
- [ ] 根 `src/lib.rs` re-export 桥接（`pub use carpai_core::completion`）
- [ ] 清理根 crate 的旧 import 路径（`rest_llm.rs`、`lsp_server.rs` 等）

### 死代码清理 + Reasonix 缓存优化
- [x] 删除孤立文件 `update.rs`、`rule_reviewer.rs`
- [x] 修复 lib.rs 缺失模块声明（`crdt`、`import`、`external`、`subscription_catalog`）
- [x] `completion/cache_aware.rs` — 三区域上下文分区构建器（Reasonix 式）
- [x] 根 `src/lib.rs` re-export 桥接（`pub use carpai_core::tools/completion`）

### 文档
- [x] `docs/REASONIX_CACHE_OPTIMIZATION.md` — 缓存优化集成方案

### Phase 1B — Agent 完整迁移
- [x] 创建 `rest_llm.rs`、`compilation_engine.rs`、`claude_agent_port.rs` 桥接模块
- [x] 添加 `jcode-tool-core` 依赖 + 注册 3 个新模块
- [x] **agent/runtime.rs** — 712 行真实 AutonomousAgent 实现替换 308 行骨架
- [x] AgentStatus 增强 (Serialize/Deserialize + is_terminal())
- [x] AutonomousAgent 完整：10 字段 + SubAgentPool + AgentRunner + CrossFileAgent

### Phase 1C — 记忆+会话迁移
- [x] 5 个孤立内存模块声明 (hierarchical, knowledge, knowledge_agents, knowledge_graph, types)
- [x] `memory/log.rs` — 10.5KB memory_log 替换骨架
- [x] `memory/prompt.rs` — 6.2KB memory_prompt 替换骨架
- [x] `memory/semantic.rs` — 14.1KB semantic_memory 替换骨架
- [x] `memory/hierarchical.rs` — 8.8KB hierarchical_memory 替换骨架
- [x] `memory/knowledge_graph.rs` — 7.9KB knowledge_graph 替换骨架
- [x] `memory/protocol.rs` — 1.9KB protocol_memory 替换骨架
- [x] `session/cost_tracker.rs` — 12.2KB session_cost_tracker 替换骨架
- [x] `session/gc.rs` — 11.1KB session_gc 替换骨架
- [x] `session/export.rs` — 2.2KB session_export 替换骨架
- [x] `session/runtime_manager.rs` — active_pids 合并
- [x] 添加 `jcode-memory-types` 依赖
- [x] 更新 session/mod.rs re-exports (cost_tracker + active_pids APIS)

---

## 🔴 Phase 剩余任务（按优先级排序）

### P0 — 编译验证 + 清理警告

| # | 任务 | 位置 | 估算 |
|---|------|------|------|
| 1 | `cargo check -p carpai-core` 验证 6 个新模块编译 | carpai-core | 5min (等待编译) |
| 2 | `cargo check -p carpai-server` 验证修复生效 | carpai-server | 5min |
| 3 | 修复 23 个 dead_code/unused_import 警告 | carpai-core 各模块 | 1h |
| 4 | 修复 `jcode-tui-markdown` unicode 字符警告 | crates/jcode-tui-markdown | 10min |
| 5 | 修复 `jcode-completion` 生命周期警告 | crates/jcode-completion | 5min |
| 6 | 修复 `jcode-unified-scheduler` dead_code | crates/jcode-unified-scheduler | 10min |
| 7 | 修复 `jcode-cpu-inference` unused import | crates/jcode-cpu-inference | 5min |

### P1 — Phase 1B: Agent 系统迁移

按照 SOLO_TURBO_TASK_LIST.md 的 Day 4-7 计划：

| # | 任务 | 源文件 → 目标文件 | 估算 |
|---|------|-------------------|------|
| 1 | 创建 `agent/mod.rs` + 子模块目录 | src/agent/ | 30min |
| 2 | 迁移 agent_runtime.rs → agent/runtime.rs | **711 行上帝模块** | 3h |
| 3 | 迁移 sub_agents.rs → agent/sub_agents.rs | 现有代码 | 1h |
| 4 | 迁移 skill_system.rs → agent/skill_system.rs | 现有代码 | 1h |
| 5 | 迁移 plan_mode.rs → agent/plan_mode.rs | 现有代码 | 30min |
| 6 | 迁移 task 系统 → agent/task/ | 5 个文件 | 3h |
| 7 | 填充 `execute_agent_turn()` 完整逻辑 | agent_loop.rs | 1h |

### P1 — Phase 1C: 记忆 + 会话系统

| # | 任务 | 源 → 目标 | 估算 |
|---|------|-----------|------|
| 1 | 迁移 13 个记忆模块 | memory*.rs → memory/ | 4h |
| 2 | 迁移 6 个会话模块 | session*.rs → session/ | 4h |

### P1 — Phase 1D: 工具 + 补全系统

| # | 任务 | 估算 |
|---|------|------|
| 1 | 迁移 4 个工具模块（tool/mcp/registry/slash） | 4h |
| 2 | 迁移 4 个补全模块（completion/engine/quality/fallback） | 4h |

### P2 — Phase 1E: 重构 + AST + Git + 错误处理

| # | 任务 | 估算 |
|---|------|------|
| 1 | 迁移 14 个重构引擎模块 | 8h |
| 2 | 迁移 8 个 AST/语义分析模块 | 4h |
| 3 | 迁移 3 个 Git 模块 + 4 个错误处理模块 | 3h |
| 4 | 死代码清理（12 个文件删除 + 归档） | 8h |

### P2 — Reasonix 缓存优化

| # | 任务 | 估算 |
|---|------|------|
| 1 | CacheAwareContextBuilder 实现 | 4h |
| 2 | 3 区域上下文分区 | 2h |
| 3 | 工具调用 4 轮校验 | 3h |
| 4 | 缓存命中率追踪 | 2h |

---

## 📊 资源估算

| 阶段 | 任务数 | 人天 | 可并行 Agent |
|------|--------|------|-------------|
| 编译验证 + 警告清理 | 7 | 0.5d | 2 (一个修警告, 一个验证) |
| Phase 1B (Agent) | 7 | 2d | 2 |
| Phase 1C (记忆+会话) | 2(19模块) | 2d | 2 |
| Phase 1D (工具+补全) | 2(8模块) | 1d | 2 |
| Phase 1E (重构+AST+Git) | 4(29模块) | 3d | 3 |
| 死代码清理 | 1(12文件) | 0.5d | 1 |
| Reasonix 缓存优化 | 4 | 1d | 2 |
| **总计** | **~27** | **~10d** | **最多 3 并行** |

---

## ⚡ 下一步执行（推荐顺序）

```
今晚: 编译验证 (P0 #1-2) → 警告清理 (P0 #3-7)
明日: Phase 1B Agent 迁移 → verify cargo check
后天: Phase 1C (记忆+会话) → verify
大后天: Phase 1D + Phase 1E → verify
最后: Reasonix 缓存优化 + 死代码清理
```
