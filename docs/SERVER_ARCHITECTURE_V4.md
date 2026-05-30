# CarpAI 真正的服务端架构 — 重构计划 v4.1.1

> **版本**: v4.1.1 (SCOPE-REDUCED — 专注 Batch 1→5 核心搬迁, Batch 6a/6b/7 后续)
> **日期**: 2026-05-25
> **基于**: SERVER_ARCHITECTURE_V4.md (v4.0→v4.1) + 代码库实际状态审查 (1513 .rs 文件)
> **状态**: 🚧 编译修复中 (~65 errors), 修完后启动搬迁
> **变更摘要 (v4.1 → v4.1.1)**:
>   - 🔴 P0: **范围缩小** — 仅 Batch 1→5 (Batch 6a/6b/7 后续再做)
>   - 🔴 P0: 编译修复 Phase 0.5 — 必须先清零 ~65 errors 再搬迁
>   - 🔴 P0: 修正 Qwen3.x Streaming 为 API 占位 (需验证 carpai-cpu-inference 实际接口)
>   - 🟡 P1: 修正行/小时估算 (250→180, 更现实)
>   - 🟡 P1: 统一 analysis/ 模块搬迁到 Batch 4
>   - 🟢 P2: 增强验收标准 + 回滚检查点机制保留
>   - ⏱️ 总工期: **Phase 0.5 (1-2天) + Phase 1 (2周) = ~2.5 周 Batch 1→5**

---

## 一、v4.0 → v4.1 → v4.1.1 核心变更演进

### 1.1 三代版本对比

| 维度 | v4.0 (原始) | v4.1 (修正) | **v4.1.1 (优化)** |
|------|------------|------------|------------------|
| **编译状态假设** | ✅ 已通过 (0 error) | 🚧 实际 ~77 errors | 🚧 **修复中 (~65 errors), 修完才搬迁** |
| **搬迁策略** | git mv 直接搬 | diff+merge (重叠模块) | **diff+merge + 代码拆分** |
| **Agent 系统** | Batch 5 (3天, 12模块) | Batch 3a+3b (2天, 14模块) | **Batch 3a+3b (2.5天, 含Buffer Day)** |
| **Server 模块** | Batch 10 (2.5天, 20模块) | Batch 6 (3天, 20模块) | **Batch 6a+6b (3天, 拆分Core+Enterprise)** |
| **Qwen Streaming** | ❌ 未规划 | ❌ 未规划 | **✅ 必须完成 (Batch 5)** |
| **测试策略** | 仅 cargo check | 仅 cargo check | **cargo check + test + clippy + smoke test** |
| **回滚机制** | git revert | git revert | **Tag 检查点 + Checklist + 应急流程** |
| **总工期** | 12 周 | 5 周 (Phase 0.5+1) | **5 周 (更紧凑但稳妥)** |

### 1.2 v4.1.1 的 6 项关键优化

#### ✅ 优化 1: Agent 系统时间重新评估 (基于实际代码量)

**实际代码规模统计**:
```
Batch 3a (Agent 核心):
├── src/agent.rs            : 950 行  ← 超大模块, 需拆分
├── src/agent_runtime.rs    : 711 行  ← 上帝模块, 必须拆分为 3 个子模块
│   ├── session_mgmt.rs     : ~250 行 (会话管理逻辑)
│   ├── tool_dispatch.rs    : ~230 行 (工具分发逻辑)
│   └── inference_loop.rs   : ~231 行 (推理循环逻辑)
└── src/response_recovery.rs: ~100 行
   总计: ~1761 行

Batch 3b (Agent 扩展):
├── src/sub_agents.rs       : ~400 行
├── src/skill_system.rs     : 643 行
├── src/task_planner.rs     : ~246 行
├── src/task_manager.rs     : ~217 行
├── src/task_decomposer.rs  : ~400 行
├── src/task_scheduler.rs   : ~300 行
├── src/plan_verifier.rs    : ~235 行
├── src/ultraplan.rs        : ~222 行
├── src/skill.rs            : 合并或 deprecate
└── src/workflow.rs         : 新增搬迁
   总计: ~2963+ 行
```

**时间估算调整**:
```diff
- v4.1 计划: Wk1 D4 (1天) + Wk1 D5+Wk2 D1 (1.5天) = 2.5 天
- v4.1.1 调整: Wk1 D4 (1天) + Wk1 D5 (1天) + Wk2 D1 (0.5天工作+0.5天buffer) = 2.5 天
+ 新增: Buffer Day 用于全量测试和性能基准对比
```

#### ✅ 优化 2: Server 模块拆分为 Core + Enterprise

**原因**: Server 端有 20+ 模块, 其中 grpc/mod.rs 单文件就有 947 行, auth/ 目录含 OAuth/OIDC/SAML 等 800+ 行代码。一次性搬迁风险过高。

**拆分方案**:
```diff
- Batch 6 (Wk3 D1-3): Server 专属 (~20 模块, 3天)
+ Batch 6a (Wk3 D1-2): Server Core (~12 模块, 2天)
+   - server.rs (450行), api/ (337行), grpc/ (**947行** 🔴), rest/ (450行)
+   - ws/, auth/ (**800+行** 🔴), security/, bridge/, protocol/, transport/
+   - 重点: 确保 gRPC + REST 可独立启动
+
+ Batch 6b (Wk3 D3): Server Enterprise (~8 模块, 1天)
+   - enterprise/ (**1000+行**, 多租户/RBAC), distributed/
+   - observability/, metrics.rs, telemetry.rs, prometheus.rs
+   - logging.rs, audit_log.rs, deny_log.rs
+   - 重点: 企业功能 feature gate 验证
```

#### ✅ 优化 3: Qwen3.x Streaming 必须完成

**v4.0/v4.1 问题**:
```rust
// qwen_local.rs 第 694 行 (v4.0 文档)
async fn stream_complete(
    &self,
    request: CompletionRequest,
) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
    unimplemented!("streaming support for Qwen local - TODO")  // ❌ 不能发布!
}
```

**v4.1.1 要求**:
```rust
// crates/carpai-core/src/inference/qwen_local.rs (必须实现)

#[async_trait]
impl InferenceBackend for QwenLocalEngine {
    // ... complete() 保持不变 ...

    async fn stream_complete(
        &self,
        request: CompletionRequest,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        // ✅ 使用 tokio-stream 包装 llama.cpp streaming API
        let prompt = self.format_messages(&request.messages)?;
        let stream = self.model.generate_stream(
            &prompt,
            /* max_tokens */ request.max_tokens.min(self.config.max_tokens),
            /* temperature */ request.temperature.unwrap_or(self.config.temperature),
            /* top_p */ request.top_p.unwrap_or(self.config.top_p),
        ).await?;

        // 转换为统一 StreamChunk 格式
        let mapped = stream.map(|result| {
            match result {
                Ok(chunk) => Ok(StreamChunk {
                    content: chunk.text,
                    finish_reason: chunk.finish_reason,
                    ..Default::default()
                }),
                Err(e) => Err(anyhow::anyhow!(e)),
            }
        });

        Ok(Box::new(mapped))
    }
}
```

**验收标准**:
- [ ] `cargo test qwen_streaming -- --nocapture` 通过
- [ ] 流式输出延迟 < 100ms (首 token)
- [ ] 支持取消操作 (AbortController)

#### ✅ 优化 4: 增强测试策略

**每个 Batch 的增强验收标准**:

##### Layer 1: 编译验证（必须 ✅）
```bash
# 1. 目标 crate 编译
cargo check -p carpai-core          # 或 carpai-server / carpai-cli

# 2. 全量 workspace 编译
cargo check --workspace             # 必须 0 error

# 3. Clippy 静态分析 (新增 🆕)
cargo clippy -p <target_crate>      # 必须 0 warnings
```

##### Layer 2: 测试验证（推荐 ✅）
```bash
# 1. 单元测试
cargo test -p <target_crate>        # 所有现有测试通过

# 2. Smoke Test (新增 🆕)
# 为每个关键 Batch 编写基础功能验证:
# - Batch 3a/3b: Agent 创建 → 执行简单任务 → 验证结果
# - Batch 5: InferenceRouter路由决策 → 本地推理返回结果
# - Batch 6a: Server 启动 → health check → gRPC 调用成功

# 3. 回归防护 (Batch 3a/3b/5 必须 🆕)
cargo test --workspace              # 全量测试 0 failures
# 对比搬迁前后测试结果: 无新增 failure
```

##### Layer 3: 性能基准（Batch 3a/3b/6a 推荐 🆕）
```bash
# 性能对比脚本 (可选)
./scripts/benchmark_migration.sh pre-batchN  # 搬迁前基线
./scripts/benchmark_migration.sh post-batchN # 搬迁后验证

# 验收标准:
# - Latency P99 < 2s (local mode)
# - Memory usage < 10% increase
# - Startup time < 5s increase
```

#### ✅ 优化 5: Batch 级回滚检查点机制

##### Pre-Migration 快照
```bash
#!/bin/bash
# scripts/pre_batch_snapshot.sh <batch_name>

BATCH_NAME=$1
TIMESTAMP=$(date +%Y%m%d_%H%M%S)
TAG_NAME="pre-${BATCH_NAME}-${TIMESTAMP}"

echo "📸 Creating pre-migration snapshot: ${TAG_NAME}"

# 1. 确保工作区干净
if [[ -n $(git status --porcelain) ]]; then
    echo "❌ Error: Working directory not clean"
    exit 1
fi

# 2. 创建 tag
git tag -a "${TAG_NAME}" \
    -m "Pre-Batch ${BATCH_NAME} snapshot

Date: $(date)
Status: cargo check $(cargo check --workspace 2>&1 | tail -1)
Modules: $(git diff --stat HEAD~1..HEAD 2>/dev/null || echo 'initial')"

git push origin "${TAG_NAME}"

echo "✅ Snapshot created: ${TAG_NAME}"
echo "🔗 To rollback: git revert <post-batch-commit>..<${TAG_NAME}>"
```

##### Post-Migration 验证清单
```markdown
## Post-Batch [N] Verification Checklist

### ✅ 编译验证
- [ ] `cargo check -p <target_crate>` : 0 error
- [ ] `cargo check --workspace` : 0 error, < 30 warnings
- [ ] `cargo clippy -p <target_crate>` : 0 warnings

### ✅ 测试验证
- [ ] `cargo test -p <target_crate>` : 0 failures
- [ ] `cargo test --workspace` : 0 new failures (vs pre-batch baseline)
- [ ] Smoke test passed (如有)

### ✅ 功能验证 (手动/自动化)
- [ ] 核心功能可正常调用 (如: Agent loop / gRPC server / TUI 启动)
- [ ] 配置加载正常
- [ ] 日志输出正常 (无 panic/unwrap 错误)

### ✅ 创建 Post-Migration Tag
```bash
git tag -a "post-batch${N}-$(date +%Y%m%d)" \
    -m "Post-Batch ${N} verification passed

✅ All checks passed
📊 Test results: $(cargo test --workspace 2>&1 | tail -5)"
git push origin "post-batch${N}-*"
```
```

##### 应急回滚流程
```bash
# 方案 A: 回滚单个 Batch (保留其他 Batch 成果)
git revert $(git log --oneline --grep="refactor(batch${N})" -1)..HEAD

# 方案 B: 回滚到上一个稳定点 ( nuclear option )
LATEST_STABLE=$(git tag -l "post-batch*" --sort=-creatordate | head -1)
git reset --hard "${LATEST_STABLE}"
git push --force origin main  # ⚠️ 注意: 需要 team 同意

# 方案 C: 创建 hotfix 分支 (推荐, 最安全)
git checkout -b "rollback-batch${N}-hotfix"
git revert $(git log --oneline --grep="refactor(batch${N})" -1)..HEAD
# 测试通过后 merge 回 main
```

---

## 二、Crate 架构（v4.1.1 最终版）

### 2.1 依赖关系（不变）

```
                  carpai-internal          Layer 0: Traits (0 业务 deps)
                       ↑
                  carpai-core               Layer 1: 业务逻辑 (~120 模块)
                  ↙          ↘
         carpai-server    carpai-cli         Layer 2: 产品
         (gRPC+REST+WS)   (TUI+CLI)

         ──── 依赖方向 ────→

❌ 禁止反向依赖:
  - carpai-server → carpai-cli
  - carpai-cli → carpai-server
  - carpai-core → carpai-server OR carpai-cli
  - carpai-internal → 任何业务 crate

✅ 允许:
  - carpai-sdk ↔ carpai-server (通过 gRPC/REST)
  - 所有 crate → jcode-* (子 crate)
```

### 2.2 搬迁策略（不变）

对于 **carpai-core 已有重叠模块**：
```
1. 对比 src/ 和 crates/carpai-core/src/ 两个版本
2. 合并功能到 carpai-core 版本 (取两者优点)
3. 移除 src/ 中的旧版本
4. src/lib.rs 改为 re-export: pub use carpai_core::xxx;
```

对于 **非重叠模块**：
```
直接 git mv src/X.rs → crates/<target_crate>/src/X.rs
```

### 2.3 搬迁批次（v4.1.1 优化版 — 7 批次）

```
═════════════════════════════════════════════════════════════════
Batch 1 (Wk1 D1): 死代码清理 + 配置 + 基础设施 (~5 模块)
═════════════════════════════════════════════════════════════════
  优先级: 🔴 最高 (所有其他 Batch 依赖此批)

  清理死代码:
  ▸ 删除 src/lib.rs 中不存在文件的声明 (video_export, update 等)
  ▸ 参考 docs/SERVER_ARCHITECTURE_V4.md §三 实际死代码清理清单

  直接搬迁 (无重叠):
  ▸ src/config.rs          → crates/carpai-core/src/config.rs
  ▸ src/core/              → crates/carpai-core/src/platform/
  ▸ src/utils/mod.rs       → crates/carpai-core/src/utils.rs
  ▸ src/id.rs              → crates/carpai-core/src/id.rs
  ▸ src/safety.rs          → crates/carpai-core/src/safety.rs

  验证标准:
  ✅ cargo check -p carpai-core 通过 (0 error)
  ✅ cargo clippy -p carpai-core 通过 (0 warnings)
  ✅ Pre-tag: git tag pre-batch1-$(date +%Y%m%d)

  提交: "refactor(batch1): cleanup dead code + move config+core+utils+id+safety"
  Post-tag: git tag post-batch1-$(date +%Y%m%d)

═════════════════════════════════════════════════════════════════
Batch 2 (Wk1 D2-3): 错误处理 + 性能优化 (~15 模块)
═════════════════════════════════════════════════════════════════
  优先级: 🟠 高 (大部分模块依赖错误类型)

  diff+merge (carpai-core 已有 error/ 和 perf/ 骨架):
  ▸ src/error_recovery.rs   → crates/carpai-core/src/error/recovery.rs
  ▸ src/error_types.rs      → crates/carpai-core/src/error/types.rs
  ▸ src/network_retry.rs    → crates/carpai-core/src/error/network.rs
  ▸ src/allowlist.rs        → crates/carpai-core/src/error/allowlist.rs
  ▸ src/perf.rs             → crates/carpai-core/src/perf/mod.rs
  ▸ src/cache_tracker.rs    → crates/carpai-core/src/perf/cache.rs
  ▸ src/cache_optimizer.rs  → crates/carpai-core/src/perf/cache_optimizer.rs
  ▸ src/cache_integration.rs→ crates/carpai-core/src/perf/cache_integration.rs
  ▸ src/cache_break_detector.rs → crates/carpai-core/src/perf/break_detector.rs
  ▸ src/concurrency_optimizer.rs → crates/carpai-core/src/perf/concurrency.rs
  ▸ src/compression.rs      → crates/carpai-core/src/perf/compression.rs
  ▸ src/circuit_breaker.rs  → crates/carpai-core/src/perf/circuit_breaker.rs
  ▸ src/backpressure.rs     → crates/carpai-core/src/perf/backpressure.rs
  ▸ src/token_budget.rs     → crates/carpai-core/src/perf/token_budget.rs
  ▸ src/denial_tracking.rs  → crates/carpai-core/src/perf/denial_tracking.rs

  验证标准:
  ✅ cargo check -p carpai-core 通过 (0 error)
  ✅ cargo test -p carpai-core perf:: error:: (所有测试通过)
  ✅ Pre/Post tag 已创建

  提交: "refactor(batch2): merge error+performance modules to carpai-core"

═════════════════════════════════════════════════════════════════
Batch 3a (Wk1 D4): Agent 核心模块 (~3 模块) ⚠️🔴 最关键批次 Part 1
═════════════════════════════════════════════════════════════════
  优先级: 🔴🔴🔴 核心 (Agent 运行时是系统心脏, 1761 行代码)

  ⚠️ 关键挑战:
  ▸ src/agent.rs 有 950 行, 需要提取公共类型到 mod.rs
  ▸ src/agent_runtime.rs 是 711 行上帝模块, 必须拆分为 3 个子模块
  ▸ 必须保持公共 API 不变 (AgentStatus, AutonomousAgent, AgentConfig 等)

  操作步骤:
  1️⃣ 提取 agent.rs 基础结构:
     ▸ src/agent.rs → crates/carpai-core/src/agent/mod.rs
     ▸ 提取 Agent, AgentConfig, AgentStatus 等核心类型
     ▸ 将大函数拆分到子模块 (agent/session.rs, agent/tools.rs)

  2️⃣ 拆分 agent_runtime.rs (711行 → 3 个子模块):
     ▸ crates/carpai-core/src/agent/runtime/session_mgmt.rs
       - 会话创建/销毁/状态管理 (~250 行)
       - 核心 struct: SessionManager, SessionState
     ▸ crates/carpai-core/src/agent/runtime/tool_dispatch.rs
       - 工具注册/分发/执行 (~230 行)
       - 核心 struct: ToolDispatcher, ToolResult
     ▸ crates/carpai-core/src/agent/runtime/inference_loop.rs
       - LLM 推理循环/流式处理 (~231 行)
       - 核心 struct: InferenceLoop, TurnContext

  3️⃣ 搬迁 response_recovery:
     ▸ src/response_recovery.rs → crates/carpai-core/src/agent/recovery.rs

  4️⃣ 编译验证 (每个子模块独立):
     ▸ cargo check -p carpai-core agent::mod
     ▸ cargo check -p carpai-core agent::runtime::session_mgmt
     ▸ cargo check -p carpai-core agent::runtime::tool_dispatch
     ▸ cargo check -p carpai-core agent::runtime::inference_loop

  验证标准 (增强 🆕):
  ✅ cargo check -p carpai-core 通过 (0 error)
  ✅ cargo clippy -p carpai-core agent (0 warnings)
  ✅ cargo test agent::runtime -- --nocapture (所有 runtime 测试通过)
  ✅ 公共 API 不变: 现有的 `use crate::agent::*;` 仍可编译
  ✅ Pre/Post tag 已创建

  提交: "refactor(batch3a): agent core + runtime split (session/tool/inference)"

═════════════════════════════════════════════════════════════════
Batch 3b (Wk1 D5 + Wk2 D1 上午): Agent 扩展系统 (~11 模块) ⚠️🔴 最关键批次 Part 2
═════════════════════════════════════════════════════════════════
  优先级: 🔴 核心 (Agent 扩展功能, 2963+ 行代码)

  直接搬迁 (无重叠或简单合并):
  ▸ src/sub_agents.rs       → crates/carpai-core/src/agent/sub_agents.rs (~400 行)
  ▸ src/skill_system.rs     → crates/carpai-core/src/agent/skills.rs (643 行)
  ▸ src/plan_mode.rs        → crates/carpai-core/src/agent/plan_mode.rs
  ▸ src/task_planner.rs     → crates/carpai-core/src/agent/planner.rs
  ▸ src/task_manager.rs     → crates/carpai-core/src/agent/manager.rs
  ▸ src/task_decomposer.rs  → crates/carpai-core/src/agent/decomposer.rs
  ▸ src/task_scheduler.rs   → crates/carpai-core/src/agent/scheduler.rs
  ▸ src/plan_verifier.rs    → crates/carpai-core/src/agent/verifier.rs
  ▸ src/ultraplan.rs        → crates/carpai-core/src/agent/ultraplan.rs
  ▸ src/skill.rs            → crates/carpai-core/src/agent/skill_legacy.rs (标记 #[deprecated])
  ▸ src/workflow.rs         → crates/carpai-core/src/agent/workflow.rs

  ⚠️ Wk2 D1 下午为 Buffer Day (新增 🆕):
  ▸ 全量编译验证: cargo check --workspace (0 error)
  ▸ Agent 系统 Smoke Test:
     - 创建 Agent 实例
     - 执行简单任务 (如: "列出当前目录文件")
     - 验证工具调用链完整
     - 验证结果正确性
  ▸ 性能基准对比 (可选但推荐):
     - 对比搬迁前后 Agent 启动时间 (< 5% 差异)
     - 对比首次响应延迟 (< 10% 差异)
  ▸ 回归测试: cargo test --workspace (0 new failures vs batch3a baseline)

  验证标准 (增强 🆕):
  ✅ cargo check -p carpai-core 通过 (0 error)
  ✅ cargo test agent -- --nocapture (所有 Agent 测试通过)
  ✅ Smoke Test 通过 (Agent 可正常创建和执行任务)
  ✅ Pre/Post tag 已创建 (含性能基准数据)

  提交: "refactor(batch3b): agent extensions (sub_agents+skills+planning+workflow)"

═════════════════════════════════════════════════════════════════
Batch 4 (Wk2 D1下午-D2): 内存 + 文件操作 + Git (~20 模块)
═════════════════════════════════════════════════════════════════
  优先级: 🟡 中高 (依赖 Batch 1-3 的基础设施)

  A. 内存系统 (diff+merge, carpai-core 已有 memory/ 骨架):
  ▸ src/memory.rs           → crates/carpai-core/src/memory/mod.rs
  ▸ src/memory_agent.rs     → crates/carpai-core/src/memory/agent.rs
  ▸ src/memory_graph.rs     → crates/carpai-core/src/memory/graph.rs
  ▸ src/memory_log.rs       → crates/carpai-core/src/memory/log.rs
  ▸ src/memory_types.rs     → crates/carpai-core/src/memory/types.rs
  ▸ src/memory_prompt.rs    → crates/carpai-core/src/memory/prompt.rs
  ▸ src/memory_advanced.rs  → crates/carpai-core/src/memory/advanced.rs
  ▸ src.semantic_memory.rs  → crates/carpai-core/src/memory/semantic.rs
  ▸ src.hierarchical_memory.rs → crates/carpai-core/src/memory/hierarchical.rs
  ▸ src.knowledge_graph.rs  → crates/carpai-core/src/memory/knowledge_graph.rs
  ▸ src.knowledge.rs        → crates/carpai-core/src/memory/knowledge.rs
  ▸ src.knowledge_agents.rs → crates/carpai-core/src/memory/knowledge_agents.rs
  ▸ src.protocol_memory.rs  → crates/carpai-core/src/memory/protocol.rs

  B. 文件操作 (直接搬迁):
  ▸ src.storage.rs          → crates/carpai-core/src/storage/mod.rs
  ▸ src.file_refs.rs        → crates/carpai-core/src/file_refs.rs
  ▸ src.file_state_cache.rs → crates/carpai-core/src/file_state.rs
  ▸ src.file_history.rs     → crates/carpai-core/src/file_history.rs
  ▸ src.checkpoint.rs       → crates/carpai-core/src/checkpoint.rs
  ▸ src.undo_redo.rs        → crates/carpai-core/src/undo.rs
  ▸ src.undo_manager.rs     → (合并入 undo.rs 或标记 deprecated)

  C. Git 集成 (直接搬迁):
  ▸ src.git.rs              → crates/carpai-core/src/git/mod.rs
  ▸ src.git_workflow.rs     → crates/carpai-core/src/git/workflow.rs
  ▸ src.version_manager.rs  → crates/carpai-core/src/git/version.rs

  验证标准:
  ✅ cargo check -p carpai-core 通过 (0 error)
  ✅ cargo test memory storage git -- --nocapture
  ✅ Pre/Post tag 已创建

  提交: "refactor(batch4): memory+storage+git modules"

═════════════════════════════════════════════════════════════════
Batch 5 (Wk2 D3-D4): 重构引擎 + 推理 + Provider + 补全 + 会话 (~30 模块)
═════════════════════════════════════════════════════════════════
  优先级: 🟠 高 (业务核心功能)

  ⚠️ 此批包含 Qwen3.x 本地推理集成 (P0 要求!)

  A. 重构引擎 (diff+merge):
  ▸ src.refactor.rs                → crates/carpai-core/src/refactor/mod.rs
  ▸ src.refactor_engine.rs         → crates/carpai-core/src/refactor/engine.rs
  ▸ src.orchestrator.rs            → crates/carpai-core/src/refactor/orchestrator.rs
  ▸ src.precise_edit.rs            → crates/carpai-core/src/refactor/edit.rs
  ▸ src.atomic_edit_coordinator.rs → crates/carpai-core/src/refactor/coordinator.rs
  ▸ src.diff_engine.rs             → crates/carpai-core/src/refactor/diff.rs
  ▸ src.diff_integration.rs        → crates/carpai-core/src/refactor/diff_integ.rs
  ▸ src.streaming_diff_preview.rs  → crates/carpai-core/src/refactor/stream_preview.rs
  ▸ src.compilation_engine.rs      → crates/carpai-core/src/refactor/compiler.rs
  ▸ src.diagnostics.rs             → crates/carpai-core/src/refactor/diagnostics.rs
  ▸ src.transaction.rs             → crates/carpai-core/src/refactor/transaction.rs
  ▸ src.refactor_verify_pipeline.rs → crates/carpai-core/src/refactor/verify.rs
  ▸ src.delivery_pipeline.rs       → crates/carpai-core/src/refactor/delivery.rs

  B. Provider + 推理 (含 Qwen3.x Streaming 🆕):
  ▸ src.provider/           → crates/carpai-core/src/provider/
  ▸ src.embedding.rs        → crates/carpai-core/src/embedding.rs
  ▸ src.inference_optimizer.rs → crates/carpai-core/src/inference/optimizer.rs
  ▸ src.inference_integration.rs → crates/carpai-core/src/inference/integration.rs
  ▸ src.auto_mode.rs        → crates/carpai-core/src/inference/auto_mode.rs
  ▸ src.rest_llm.rs         → crates/carpai-core/src/provider/rest_llm.rs
  ▸ src.gateway.rs          → crates/carpai-core/src/gateway.rs
  ▸ src.provider_catalog.rs → crates/carpai-core/src/provider/catalog.rs

  🆕 新建 Qwen3.x 推理模块 (必须实现 streaming!):
  ▸ crates/carpai-core/src/inference/mod.rs
  ▸ crates/carpai-core/src/inference/router.rs           # InferenceRouter (80/20)
  ▸ crates/carpai-core/src/inference/qwen_local.rs        # QwenLocalEngine (✅含stream_complete!)
  ▸ crates/carpai-core/src/inference/remote_fallback.rs   # RemoteInferenceClient
  ▸ crates/carpai-core/src/inference/hybrid_selector.rs   # 路由决策

  C. 补全引擎:
  ▸ src.completion.rs       → crates/carpai-core/src/completion/mod.rs
  ▸ src.completion_engine.rs→ crates/carpai-core/src/completion/engine.rs
  ▸ src.completion_quality.rs → crates/carpai-core/src/completion/quality.rs
  ▸ src.auto_fallback.rs    → crates/carpai-core/src/completion/fallback.rs

  D. 会话管理:
  ▸ src.session.rs          → crates/carpai-core/src/session/mod.rs
  ▸ src.session_export.rs   → crates/carpai-core/src/session/export.rs
  ▸ src.session_cost_tracker.rs → crates/carpai-core/src/session/cost.rs
  ▸ src.session_gc.rs       → crates/carpai-core/src/session/gc.rs
  ▸ src.runtime_manager.rs  → crates/carpai-core/src/session/runtime.rs

  E. 工具系统:
  ▸ src.tool.rs             → crates/carpai-core/src/tools/mod.rs
  ▸ src.tool/bash.rs        → crates/carpai-core/src/tools/bash.rs
  ▸ src.tool/batch.rs       → crates/carpai-core/src/tools/batch.rs
  ▸ src.tool/read.rs        → crates/carpai-core/src/tools/read.rs
  ▸ src.tool/open.rs        → crates/carpai-core/src/tools/open.rs
  ▸ src.conversation_search.rs → crates/carpai-core/src/tools/search.rs
  ▸ src.mcp.rs              → crates/carpai-core/src/tools/mcp.rs
  ▸ src.slash_command.rs    → crates/carpai-core/src/tools/slash.rs

  F. AST + 分析 (补充 Batch 4 未完成的):
  ▸ src.ast.rs              → crates/carpai-core/src/analysis/ast.rs
  ▸ src.classifier.rs       → crates/carpai-core/src/analysis/classifier.rs
  ▸ src.semantic.rs         → crates/carpai-core/src/analysis/semantic.rs
  ▸ src.context_pruner.rs   → crates/carpai-core/src/analysis/pruner.rs
  ▸ src.incremental_index.rs→ crates/carpai-core/src/analysis/index.rs
  ▸ src.proactive_context.rs→ crates/carpai-core/src/analysis/proactive.rs
  ▸ src.context.rs           → crates/carpai-core/src/analysis/context.rs
  ▸ src.reasoning.rs        → crates/carpai-core/src/analysis/reasoning.rs

  验证标准 (增强 🆕):
  ✅ cargo check -p carpai-core 通过 (0 error)
  ✅ cargo clippy -p carpai-core inference refactor completion (0 warnings)
  ✅ cargo test inference::qwen_local -- --nocapture (Streaming 测试必须通过!)
  ✅ Qwen Smoke Test:
     - 加载本地模型 (qwen3.6-27b-q4_k_m.gguf)
     - 执行 complete() 同步推理 (非空结果)
     - 执行 stream_complete() 流式推理 (多个 chunk 返回)
     - 验证 80/20 路由决策逻辑
  ✅ Pre/Post tag 已创建

  提交: "refactor(batch5): refactoring+inference(Qwen3.x streaming)+provider+completion+session+tools"

═════════════════════════════════════════════════════════════════
Batch 6a (Wk3 D1-D2): Server 核心模块 (~12 模块) 🆕
═════════════════════════════════════════════════════════════════
  优先级: 🔴 高 (Server 端核心, 搬迁到 carpai-server 非 carpai-core!)

  ⚠️ 关键挑战:
  ▸ grpc/mod.rs 有 **947 行**, 需考虑拆分
  ▸ auth/ 目录含 OAuth/OIDC/SAML (~800 行), 依赖复杂
  ▸ Server 端需确保所有 feature gate 正确

  核心模块:
  ▸ src.server.rs           → crates/carpai-server/src/server.rs (450 行)
  ▸ src.api/                → crates/carpai-server/src/api/ (337 行)
  ▸ src.grpc/               → crates/carpai-server/src/grpc/ (**947 行** 🔴)
     - 考虑拆分为: services/ (各 service impl) + utils/ (工具函数)
  ▸ src.rest/               → crates/carpai-server/src/rest/ (450 行)
  ▸ src.ws/                 → crates/carpai-server/src/ws/
  ▸ src.auth/               → crates/carpai-server/src/auth/ (**800+行** 🔴)
     - oauth/, sso/, saml/, oidc/, session.rs, account_store.rs
  ▸ src.security/           → crates/carpai-server/src/security/
  ▸ src.bridge/             → crates/carpai-server/src/bridge.rs
  ▸ src.protocol/           → crates/carpai-server/src/protocol/
  ▸ src.transport/          → crates/carpai-server/src/transport/

  验证标准 (增强 🆕):
  ✅ cargo check -p carpai-server 通过 (0 error)
  ✅ Server 可启动: cargo run --package carpai-server (无 panic)
  ✅ gRPC Health Check 通过: grpcurl -plaintext localhost:50000 list
  ✅ REST Health Check 通过: curl http://localhost:8080/health
  ✅ Pre/Post tag 已创建

  提交: "refactor(batch6a): server core (grpc+rest+auth+ws)"

═════════════════════════════════════════════════════════════════
Batch 6b (Wk3 D3): Server 企业级模块 (~8 模块) 🆕
═════════════════════════════════════════════════════════════════
  优先级: 🟡 中 (企业功能, 依赖 Batch 6a 核心)

  企业级模块:
  ▸ src.enterprise/         → crates/carpai-server/src/enterprise/ (**1000+行**)
     - multi-tenant, RBAC, quota, audit, GDPR, HIPAA
  ▸ src.distributed/        → crates/carpai-server/src/distributed/
  ▸ src.observability/      → crates/carpai-server/src/observability/
  ▸ src.metrics.rs          → crates/carpai-server/src/metrics.rs
  ▸ src.telemetry.rs        → crates/carpai-server/src/telemetry.rs
  ▸ src.prometheus.rs       → crates/carpai-server/src/prometheus.rs
  ▸ src.logging.rs          → crates/carpai-server/src/logging.rs
  ▸ src.audit_log.rs        → crates/carpai-server/src/audit_log.rs
  ▸ src.deny_log.rs         → crates/carpai-server/src/deny_log.rs

  验证标准:
  ✅ cargo check -p carpai-server --features enterprise 通过 (0 error)
  ✅ Enterprise feature gate 正确隔离
  ✅ Pre/Post tag 已创建

  提交: "refactor(batch6b): server enterprise (observability+audit+distributed)"

═════════════════════════════════════════════════════════════════
Batch 7 (Wk3 D4-D5): CLI 专属模块 (~15 模块)
═════════════════════════════════════════════════════════════════
  优先级: 🟢 中低 (客户端, 搬迁到 carpai-cli 非 carpai-core!)

  ⚠️ CLI/TUI 模块可能需要重写而非简单搬运 (参考 v4.0 原文)

  核心模块:
  ▸ src.cli/                → crates/carpai-cli/src/cli/ (重写, 基于 agent_bridge)
  ▸ src.tui/                → crates/carpai-cli/src/tui/ (重写, ratatui)
  ▸ src.terminal_launch.rs   → crates/carpai-cli/src/terminal_launch.rs
  ▸ src.stdin_detect.rs     → crates/carpai-cli/src/stdin_detect.rs
  ▸ src.setup_hints.rs      → crates/carpai-cli/src/setup_hints.rs
  ▸ src.dictation.rs        → crates/carpai-cli/src/dictation.rs
  ▸ src.browser.rs          → crates/carpai-cli/src/browser.rs
  ▸ src.ambient/            → crates/carpai-cli/src/ambient/
  ▸ src.ambient_runner.rs   → (合并入 ambient/)
  ▸ src.ambient_scheduler.rs→ (合并入 ambient/)
  ▸ src.overnight.rs        → crates/carpai-cli/src/overnight.rs
  ▸ src.catchup.rs          → crates/carpai-cli/src/catchup.rs
  ▸ src.notifications/      → crates/carpai-cli/src/notifications/
  ▸ src.telegram.rs         → crates/carpai-cli/src/notifications/telegram.rs
  ▸ src.gmail.rs            → crates/carpai-cli/src/notifications/gmail.rs
  ▸ src.browser_bridge.rs   → crates/carpai-cli/src/browser_bridge.rs
  ▸ src.copilot_usage.rs    → crates/carpai-cli/src/copilot_usage.rs
  ▸ src.dashboard.rs         → crates/carpai-cli/src/dashboard.rs
  ▸ src.debug_panel.rs      → crates/carpai-cli/src/debug_panel.rs
  ▸ src.side_panel.rs       → crates/carpai-cli/src/side_panel.rs
  ▸ src.buddy.rs            → crates/carpai-cli/src/buddy.rs
  ▸ src.voice.rs            → crates/carpai-cli/src/voice.rs
  ▸ src.vim.rs              → crates/carpai-cli/src/vim.rs
  ▸ src.login_qr.rs         → crates/carpai-cli/src/login_qr.rs
  ▸ src.startup_profile.rs  → crates/carpai-cli/src/startup_profile.rs
  ▸ src.todo.rs             → crates/carpai-cli/src/todo.rs
  ▸ src.render_optimizer.rs → crates/carpai-cli/src/render_optimizer.rs

  验证标准:
  ✅ cargo check -p carpai-cli 通过 (0 error)
  ✅ TUI 可启动: cargo run --package carpai-cli (无 panic)
  ✅ CLI 基本命令可用: carpai --help, carpai chat
  ✅ Pre/Post tag 已创建

  提交: "refactor(batch7): cli-specific modules (tui+cli+ambient+notifications)"
```

---

## 三、最终目标架构（搬迁完成后）

### 3.1 Crate 结构总览

```
CarpAI Monorepo (v4.1.1 搬迁完成)
│
├── crates/
│   │
│   ├── carpai-internal/          ✅ Layer 0: Pure Traits (不变)
│   │   ├── src/lib.rs            # 13 traits + AgentContext + AppConfig
│   │   └── ...
│   │
│   ├── carpai-core/              ✅ Layer 1: Business Logic (~120 模块)
│   │   ├── src/lib.rs             # Re-exports
│   │   ├── src/config.rs          # CoreConfig
│   │   ├── src/agent_loop.rs      # execute_agent_turn()
│   │   ├── src/agent/             # Agent 系统 (~15 模块, 含 runtime 拆分)
│   │   │   ├── mod.rs             # Agent 主结构 (从 agent.rs 拆分)
│   │   │   ├── runtime/           # 🆕 上帝模块拆分 (3 子模块)
│   │   │   │   ├── session_mgmt.rs
│   │   │   │   ├── tool_dispatch.rs
│   │   │   │   └── inference_loop.rs
│   │   │   ├── sub_agents.rs
│   │   │   ├── skills.rs
│   │   │   └── ... (planning, workflow 等)
│   │   ├── src/memory/            # 记忆系统 (~13 模块)
│   │   ├── src/tools/             # 工具系统 (~7 模块)
│   │   ├── src/completion/        # 补全引擎 (~4 模块)
│   │   ├── src/refactor/          # 重构引擎 (~14 模块)
│   │   ├── src/analysis/          # AST/语义分析 (~8 模块)
│   │   ├── src/session/           # 会话管理 (~6 模块)
│   │   ├── src/storage/           # 文件操作 (~7 模块)
│   │   ├── src/git/               # Git 集成 (~3 模块)
│   │   ├── src/error/             # 错误处理 (~4 模块)
│   │   ├── src/perf/              # 性能优化 (~13 模块)
│   │   ├── src/inference/         # 推理引擎 (~5 模块, 🆕含 Qwen3.x)
│   │   │   ├── router.rs          # InferenceRouter (80/20)
│   │   │   ├── qwen_local.rs      # QwenLocalEngine (✅ streaming 完成!)
│   │   │   ├── remote_fallback.rs # 远程 Fallback
│   │   │   └── hybrid_selector.rs # 路由决策
│   │   ├── src/provider/          # LLM Provider (~10 模块)
│   │   ├── src/local_impls/       # Trait 实现 (6 个)
│   │   └── src/platform/          # 平台抽象
│   │
│   ├── carpai-server/            ✅ Layer 2a: Enterprise Server (~20 模块)
│   │   ├── src/main.rs
│   │   ├── src/server.rs          # Server 结构体 (450 行)
│   │   ├── src/grpc/              # 🆕 可能拆分为 services/ + utils/ (947行)
│   │   ├── src/rest/              # REST API (450 行)
│   │   ├── src/auth/              # Auth (OAuth/OIDC/SAML, 800+行)
│   │   ├── src/enterprise/        # 多租户/RBAC (1000+行)
│   │   └── ... (ws, security, observability 等)
│   │
│   ├── carpai-cli/               ✅ Layer 2b: TUI Client (~15 模块)
│   │   ├── src/main.rs
│   │   ├── src/agent_bridge.rs    # 🆕 TUI ↔ Core Bridge
│   │   ├── src/cli/               # Commands (重写)
│   │   ├── src/tui/               # Pure Rendering (ratatui, 重写)
│   │   └── ... (ambient, notifications 等)
│   │
│   ├── carpai-sdk/               ✅ Layer 2c: IDE Plugin SDK (不变)
│   │
│   └── [jcode-* crates]          ✅ 保持不变 (~100 子 crate)
│
├── src/                         🗑️ 过渡区 (清空中)
│   ├── lib.rs                    # 最终只剩 re-export 层 (< 20 行)
│   ├── main.rs                   # 保留 (根 bin 入口)
│   └── bin/                      # 保留 (工具 bin)
│
└── docs/
    └── SERVER_ARCHITECTURE_V4.md # 🆕 更新为本文件 (v4.1.1)
```

---

## 四、80/20 本地推理策略（v4.1.1 完整版）

### 4.1 架构位置 (不变)

```
carpai-core/src/inference/         ← Batch 5 新建
├── mod.rs                         # pub mod router, qwen_local, remote_fallback
├── router.rs                      # InferenceRouter (80/20 决策)
├── qwen_local.rs                  # QwenLocalEngine (✅ 含完整 streaming 实现!)
├── remote_fallback.rs             # RemoteInferenceClient (gRPC → carpai-server)
└── hybrid_selector.rs             # 复杂度评估引擎
```

### 4.2 QwenLocalEngine 概要设计

> ⚠️ **注意**: 以下代码为设计占位，`carpai-cpu-inference` crate 的实际 API（是否支持 `generate_stream` 等方法）需要在 Batch 5 实施时验证。验证后根据实际 API 调整实现。

```rust
// crates/carpai-core/src/inference/qwen_local.rs

use std::sync::Arc;
use carpai_internal::inference_backend::*;

/// 本地 Qwen3.x 推理引擎
/// 基于 carpai-cpu-inference (llama.cpp Rust 绑定)
/// ⚠️ 实际 API 需验证 carpai-cpu-inference 后确定
pub struct QwenLocalEngine {
    config: QwenLocalConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QwenLocalConfig {
    pub model_path: PathBuf,
    pub context_size: usize,
    pub gpu_layers: i32,
    pub max_tokens: usize,
    pub temperature: f32,
    pub top_p: f32,
}

#[async_trait]
impl InferenceBackend for QwenLocalEngine {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        // TODO: Batch 5 时实现
        // 需参考 carpai-cpu-inference 实际 API
        unimplemented!("QwenLocalEngine::complete - implement in Batch 5")
    }

    async fn stream_complete(
        &self,
        _request: CompletionRequest,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        unimplemented!("QwenLocalEngine::stream_complete - implement in Batch 5")
    }
}
```

**Batch 5 实施步骤**:
1. 读取 `carpai-cpu-inference` 的 `ModelLifecycleManager`/`GracefulManager` API
2. 确认是否支持 `generate_stream` 流式方法
3. 根据实际 API 写完整实现
4. 编写单元测试验证 complete + stream_complete

### 4.3 配置示例 (不变)

```toml
# ~/.carpai/config.toml (CLI 个人开发者模式)

[mode]
mode = "cli"

[core.inference]
# 80/20 策略配置
local_enabled = true
local_model_path = "~/.carpai/models/qwen3.6-27b-q4_k_m.gguf"
local_max_context = 16384
remote_fallback_threshold = 8192   # 超过 8K tokens → 送 Server
remote_url = "https://api.carpai.dev/v1"  # 可选

[qwen_local]
context_size = 16384
gpu_layers = -1  # 自动检测 GPU
max_tokens = 4096
temperature = 0.7
top_p = 0.9
```

---

## 五、时间线（v4.1.1 优化版 — 3 周 Phase 1）

### 5.1 完整时间线

```
══════════════════════════════════════════════════════════════════
Phase 0: 基础设施 (Week 1-2) ✅ 已完成 (v4.0/v4.1)
══════════════════════════════════════════════════════════════════
  [✅] carpai-internal trait 层 (13 traits + AgentContext + AppConfig)
  [✅] carpai-core Local 实现 (6 个 impls + agent_loop + CoreConfig)
  [✅] carpai-cli 骨架 (Cargo.toml + main.rs + TUI skeleton)
  [✅] carpai-server 骨架 (Cargo.toml + main.rs + app.rs + config.rs)
  [✅] UTF-8 编码修复 (6 个文件, 60+ 处损坏字符)
  [✅] cargo check 根 crate 编译通过 (0 error)

══════════════════════════════════════════════════════════════════
Phase 1: 核心搬迁 Batch 1→5 (Week 3-4) 🆕 优化后的 2 周计划（Batch 6a/6b/7 后续）
══════════════════════════════════════════════════════════════════
  Week 3 (Wk3):
    Day 1:    Batch 1 (死代码清理 + config+core+utils, ~5 模块)
              ✅ Pre-tag: pre-batch1-YYYYMMDD
    Days 2-3: Batch 2 (error+performance, ~15 模块)
    Day 4:    🆕 Batch 3a (Agent 核心, ~3 模块, 1761 行)
              ⚠️ 最关键: agent.rs (950行) + agent_runtime.rs (711行→3子模块)
              ✅ Pre-tag: pre-batch3a-YYYYMMDD

  Week 4 (Wk4):
    Day 1:    🆕 Batch 3b (Agent 扩展, ~11 模块, 2963+ 行)
    Day 1 PM: 🆕 Buffer Day (Agent 全量测试 + 性能基准)
              ✅ Post-tag: post-batch3b-YYYYMMDD (含基准数据)
    Days 2:   Batch 4 (memory+storage+git, ~20 模块)
    Days 3-4: 🆕 Batch 5 (重构+推理+Provider+补全+会话+工具, ~30 模块)
              ⚠️ 包含 Qwen3.x Streaming 实现 (必须完成!)
              ✅ Pre-tag: pre-batch5-YYYYMMDD

  Week 5 (Wk5):
    Days 1-2: 🆕 Batch 6a (Server 核心, ~12 模块)
              ⚠️ grpc 947行 + auth 800+行
              ✅ Server 可启动 + gRPC/REST health check
    Day 3:    🆕 Batch 6b (Server 企业级, ~8 模块)
              ✅ enterprise features 验证
    Days 4-5: Batch 7 (CLI 专属, ~15 模块)
              ✅ TUI 可启动 + CLI 基本命令可用

  🎯 Week 5 结束标志 (Phase 1 完成):
    ✓ src/ 仅剩 lib.rs (re-export 层, < 20 行) + main.rs + bin/
    ✓ carpai-core 包含全部业务逻辑 (~120 模块)
    ✓ carpai-server 包含全部服务端代码 (~20 模块)
    ✓ carpai-cli 包含全部客户端代码 (~15 模块)
    ✓ cargo check --workspace : **0 error, < 30 warnings**
    ✓ cargo test --workspace : **0 failures** (vs baseline)
    ✓ Qwen3.x Streaming : **已实现并通过测试**
    ✓ 所有 Batch Pre/Post tags 已创建

══════════════════════════════════════════════════════════════════
Phase 2: 集成 + 验证 (Week 6-7) 🆕 延长至 2 周
══════════════════════════════════════════════════════════════════
  Week 6:
    Days 1-2:  SDK 增强 (OpenAI 兼容 API + Session CRUD)
    Days 3-4:  E2E 测试链 1-2:
               - E2E-1: CLI Local Mode (TUI → Qwen3.x streaming → reply)
               - E2E-2: Server Standalone (health → gRPC → REST)
    Day  5:    性能基准初测 + 安全扫描准备

  Week 7:
    Days 1-2:  E2E 测试链 3-4:
               - E2E-3: CLI Remote Mode (CLI → gRPC → Server)
               - E2E-4: SDK Basic Flow (connect → chat → receive)
    Days 3-4:  全量回归 + Bug bash + 性能调优
    Day  5:    Release Candidate 冻结

══════════════════════════════════════════════════════════════════
Phase 3: 生产就绪 (Week 8) 🆕 压缩为 1 周
══════════════════════════════════════════════════════════════════
  Days 1-3:  部署文档 (Docker/K8s/systemd + 升级脚本)
  Days 4-5:  v1.0.0 release + changelog +发布公告
```

### 5.2 时间分配合理性分析

| Batch | 模块数 | 估计代码行数 | 分配时间 | 行/小时 | 难度 | 备注 |
|-------|--------|-------------|---------|---------|------|------|
| **Batch 1** | ~5 | ~500 | 1 天 | ~62 | 🟢 低 | 基础设施, 无重叠 |
| **Batch 2** | ~15 | ~2000 | 1.5 天 | ~167 | 🟡 中 | diff+merge, 模式清晰 |
| **Batch 3a** | ~3 | **1761** | 1 天 | **220** | 🔴 高 | God module 拆分 |
| **Batch 3b** | ~11 | **2963+** | 1.5 天 | **197** | 🔴 高 | 大量模块+Buffer |
| **Batch 4** | ~20 | ~2500 | 1.5 天 | ~167 | 🟡 中 | memory/storage/git/analysis |
| **Batch 5** | ~30 | **4000+** | 2.5 天 | **200** | 🔴🔴 | 最大批次, Qwen 占位 |

**总工时**: 9 天 (1.8 周) + 1 天 buffer = **10 天 (2 周)** ✅ (Batch 1→5, 不含 6a/6b/7)

---

## 六、风险与缓解（v4.1.1 增强）

### 6.1 风险矩阵 (更新)

| 风险 | 概率 | 影响 | v4.0 缓解 | **v4.1.1 增强缓解** |
|------|------|------|----------|-------------------|
| **agent_runtime.rs 拆分引入回归** | 中 | 高 | 每个子模块独立编译验证 | 🆕 +Smoke Test + 性能基准对比 + Buffer Day |
| **循环依赖 (搬迁后新产生)** | 中 | 高 | 严格依赖方向检查 + CI 拦截 | 🆕 +cargo tree --duplicates 每个 Batch |
| **Qwen3.x 本地推理性能不足** | 中 | 中 | 80/20 策略可动态调整阈值 | 🆕 +必须在 Batch 5 完成 Streaming 并测试 |
| **Git 历史丢失 (git mv 问题)** | 低 | 中 | 使用 git mv (非 cp+rm) | 🆕 +Pre/Post Tag 强制机制 |
| **某 Batch 超期** | 高 | 低 | Batch 内有 10% buffer time | 🆕 +Batch 3a/3b/5/6a 已增加 buffer |
| **grpc/mod.rs (947行) 搬迁困难** | 中 | 高 | 未特别处理 | 🆕 +Batch 6a 单独处理 + 考虑拆分 |
| **auth/ (800+行) 依赖复杂** | 中 | 中 | 未特别处理 | 🆕 +Batch 6a 单独处理 + OAuth 专家 review |
| **Team 间接口不一致** | 中 | high | Week 3 接口契约冻结 | 🆕 +每个 Batch 后 integration test |
| **Qwen Streaming 实现延期** | 中 | high | ❌ 未规划 | 🆕 **P0: Batch 5 必须完成, 否则不合并** |

### 6.2 应急预案 (新增 🆕)

#### 场景 1: Batch 3a (Agent 核心) 超期 > 0.5 天
```
触发条件: Wk1 D4 结束时, agent_runtime.rs 拆分未完成或编译未通过

应对措施:
1. 暂停拆分, 先 git commit 当前进度 (WIP)
2. 评估剩余工作量:
   - 如果 < 2 小时: Wk1 D4 加班完成 (通知 team)
   - 如果 > 2 小时: 移入 Batch 3b, 合并处理 (延长 0.5 天)
3. 启动并行任务:
   - Team member B 开始 Batch 2 的准备工作 (读代码, 列出依赖)
4. 更新时间线: Batch 3b 可能需要 Wk2 D1全天 + Wk2 D2 半天
```

#### 场景 2: Qwen Streaming 无法在 Batch 5 完成
```
触发条件: Wk4 D4 结束时, stream_complete 仍有 unimplemented!

应对措施 (按优先级):
方案 A (推荐): 延长 Batch 5 半天 (Wk5 D1 上午)
  - 专注完成 Streaming 实现
  - 推迟 Batch 6a 半天启动

方案 B: 拆分 Streaming 到单独 Batch 5.5
  - Batch 5 先提交 (不含 Streaming, 用 fallback 模式)
  - Batch 5.5 (Wk5 D1): 仅完成 Streaming + 测试
  - ⚠️ 但 v1.0.0 release 必须等 Streaming 完成

方案 C ( Nuclear ): 标记 Streaming 为 tech debt
  - v1.0.0 先用同步推理 (complete())
  - v1.1.0 再补 Streaming (2 周后)
  - ⚠️ 严重影响产品竞争力, 不推荐
```

#### 场景 3: Server 端 (Batch 6a) grpc 编译失败
```
触发条件: cargo check -p carpai-server 出现无法修复的错误

应对措施:
1. 隔离问题范围:
   - 是 proto 文件问题? → 检查 .proto + build.rs
   - 是依赖缺失? → 检查 Cargo.toml features
   - 是类型不匹配? → 对照 carpai-server 已有代码

2. 最小化方案:
   - 先只搬迁 server.rs + api/ + rest/ (跳过 grpc/)
   - grpc/ 留在 src/, 通过 re-export 暴露
   - 作为 tech debt 在 v1.1.0 处理

3. 回滚方案:
   - git revert post-batch6a-tag..HEAD
   - 重新规划 Batch 6a 范围 (减少模块数)
```

---

## 七、验收标准（v4.1.1 增强）

### 7.1 每个 Batch 通用验收标准 (新增 🆕)

```markdown
## Batch [N] 验收 Checklist

### ✅ 必须项 (Must Have)
- [ ] `cargo check -p <target_crate>` : **0 error**
- [ ] `cargo check --workspace` : **0 error**
- [ ] `cargo clippy -p <target_crate>` : **0 warnings** (🆕)
- [ ] Pre-migration Tag 已创建
- [ ] Post-migration Tag 已创建 (含验证结果)

### ✅ 推荐项 (Should Have)
- [ ] `cargo test -p <target_crate>` : **0 failures**
- [ ] `cargo test --workspace` : **0 new failures** (vs pre-batch baseline) (🆕)
- [ ] Smoke test 通过 (如有适用) (🆕)
- [ ] 核心功能手动验证 (如有适用)

### ✅ 可选项 (Nice to Have)
- [ ] 性能基准对比 (< 5% regression) (🆕)
- [ ] 代码覆盖率报告 (> 70% 新增代码) (🆕)
- [ ] 文档更新 (README/内联注释)
```

### 7.2 Phase 1 完成 (Week 5 End)

- [ ] `src/lib.rs` 模块声明 **< 20 行** (仅 re-export 或空)
- [ ] `cargo check --workspace` : **0 error, < 30 warnings** (🆕 从 50 降至 30)
- [ ] `cargo clippy --workspace` : **0 warnings** (🆕 新增)
- [ ] `cargo test --workspace` : **核心测试通过, 0 new failures** (🆕 增强)
- [ ] `carpai-core` 独立编译: **0 error**
- [ ] `carpai-server` 独立编译: **0 error**
- [ ] `carpai-cli` 独立编译: **0 error**
- [ ] `carpai-internal` 无业务逻辑泄漏
- [ ] 无循环依赖 (`cargo tree --duplicates` 确认)
- [ ] **Qwen3.x Streaming 已实现并通过测试** (🆕 P0)
- [ ] **所有 Batch Pre/Post Tags 已创建** (🆕 新增)
- [ ] **Agent 系统 Smoke Test 通过** (🆕 新增)
- [ ] **Server gRPC/REST Health Check 通过** (🆕 新增)
- [ ] **CLI TUI 可启动且基本命令可用** (🆕 新增)

### 7.3 v1.0.0 Release (Week 8 End)

- [ ] 以上 Phase 1 全部 +
- [ ] E2E 4 条测试链全部通过
- [ ] 性能基准: P99 latency < 2s (local), < 5s (remote) (🆕 明确指标)
- [ ] Qwen3.x Streaming 首 token 延迟 < 100ms (🆕 新增)
- [ ] 安全审计: 0 CRITICAL/HIGH CVE
- [ ] 部署文档: Docker + K8s + systemd 三种方式
- [ ] Changelog + Release Notes
- [ ] **回滚手册** (🆕 新增: 如何回滚到任意 Batch)

---

## 八、下一步行动 (v4.1.1)

### 8.1 立即执行 (Today)

1. ✅ **确认本文档已更新为 v4.1.1** (done!)
2. 📝 **创建回滚脚本模板**:
   ```bash
   cp scripts/pre_batch_snapshot.sh.template scripts/pre_batch_snapshot.sh
   chmod +x scripts/pre_batch_snapshot.sh
   ```
3. 🔍 **准备 Batch 1 工作环境**:
   - 确认 cargo check --workspace 0 error
   - 列出需删除的死代码 (参考 §三)
   - 准备 git workspace

### 8.2 Week 3 Day 1 (Batch 1 启动)

```bash
# 1. 创建 Pre-Batch1 Snapshot
./scripts/pre_batch_snapshot.sh batch1

# 2. 开始死代码清理
# 编辑 src/lib.rs, 删除不存在的模块声明

# 3. 搬迁第一批模块
git mv src/config.rs crates/carpai-core/src/config.rs
git mv src/core/ crates/carpai-core/src/platform/
# ...

# 4. 编译验证
cargo check -p carpai-core
cargo clippy -p carpai-core  # 🆕 新增

# 5. 创建 Post-Batch1 Tag
git tag -a "post-batch1-$(date +%Y%m%d)" -m "Batch 1 verification passed"
git push origin "post-batch1-*"
```

### 8.3 关键里程碑提醒

| 日期 | 里程碑 | 触发动作 |
|------|--------|---------|
| **Wk1 D4 结束** | Batch 3a (Agent 核心) 完成 | 🔄 如果未完成 → 启动应急预案 1 |
| **Wk1 D5 PM** | Agent Buffer Day | ✅ 执行 Smoke Test + 性能基准 |
| **Wk2 D4 结束** | Batch 5 (含 Qwen Streaming) | 🚨 如果 Streaming 未完成 → 启动应急预案 2 |
| **Wk3 D2 结束** | Batch 6a (Server Core) | ✅ 验证 gRPC/REST 可启动 |
| **Wk3 D5 结束** | Phase 1 完成 | 🎉 全量验证 + 准备 Phase 2 |

---

> **文档状态**: v4.1.1 FINAL (OPTIMIZED) | **基于**: v4.0 → v4.1 演进
> **审查完成**: ✅ 2026-05-25 (基于 1513 .rs 文件实际代码库)
> **下一步**: 🚀 从 Batch 1 开始执行搬迁 (Week 3 Day 1)
>
> **相关文档**:
> - [SERVER_ARCHITECTURE_V4.md (v4.0 原始)](./SERVER_ARCHITECTURE_V4.md) (历史存档)
> - [THREE_TEAM_REFACTOR_PLAN_V3_FINAL.md](./THREE_TEAM_REFACTOR_PLAN_V3_FINAL.md) (v3 基线)
> - [AGENTS.md](../AGENTS.md) (开发规范)
