# CarpAI 修复与推进计划

> 最后更新: 2026-05-29 11:30
> 最新 commit: 606bfbeb

---

## ✅ 已完成

### Phase 0.5 — 编译修复
- [x] 修复 `crates/carpai-server/src/app.rs` 的 git 合并冲突标记
- [x] 创建 `crates/carpai-llm/` (Cargo.toml + lib.rs)
- [x] 验证 `carpai-swarm-core` ✅ 编译通过

### Phase 1A — 6 个 Local Stub 实现
- [x] `InProcessEventBus` — tokio::broadcast 完整 EventBus
- [x] `LocalFileSessionStore` — JSONL 持久化 + 内存缓存
- [x] `LocalFileSystem` — 路径沙箱 + tokio::fs
- [x] `LocalToolExecutor` — 并发控制 + shell 执行
- [x] `LocalMemoryBackend` — JSONL 持久化 + dedup
- [x] `SidecarInferenceBackend` — HTTP 调用 Ollama/OpenAI API
- [x] `build_local_agent_context()` 已激活

### Phase 1B — Agent 系统完整迁移
- [x] `agent/runtime.rs` — 712 行 AutonomousAgent 替换 308 行骨架
- [x] `rest_llm.rs`、`compilation_engine.rs`、`claude_agent_port.rs` 桥接模块
- [x] 添加 `carpai-tool-core` 依赖

### Phase 1C — 记忆+会话迁移
- [x] 5 个孤立内存模块声明
- [x] `memory/log.rs`、`prompt.rs`、`semantic.rs`、`hierarchical.rs`、`protocol.rs` 迁移
- [x] `session/cost_tracker.rs`、`gc.rs`、`export.rs` 迁移
- [x] `session/runtime_manager.rs` active_pids 合并
- [x] `session/session_main_full.rs` 54KB session 迁移 (import 重写)
- [x] 添加 `carpai-memory-types`、`carpai-storage` 依赖

### Phase 1D — 工具+补全 (已预先就绪)
- [x] `tools/mcp.rs` 53KB、`tools/registry.rs` 47KB、`tools/slash_command.rs` 28KB
- [x] `completion/engine.rs` 22KB、`quality.rs` 28KB、`fallback.rs` 10KB

### Phase 1E — 重构+AST+Git+错误 (已预先就绪)
- [x] refactoring/ (10 files)、analysis/ (5 files)、git/ (3 files)、error/ (5 files)

### Reasonix 缓存优化 (全链路)
- [x] `completion/cache_aware.rs` — 三区上下文分区 + PrefixSnapshot
- [x] `completion/cache_tracker.rs` — 缓存命中率追踪
- [x] `completion/cache_health.rs` — 综合健康仪表盘
- [x] `completion/deepseek_optimizer.rs` — DeepSeek 确定性序列化
- [x] `tools/tool_call_repair.rs` — 4轮校验 + LLM 第5轮回退
- [x] `completion/fallback.rs` — FallbackStrategy (Hybrid/CostAware/LatencyAware)
- [x] `completion/moa_learner.rs` — MoA 自动路由权重学习
- [x] prefix lock 强制所有动态内容走 draft 区
- [x] llama.cpp `--cache-type-k f16` 前缀缓存

### 并行 Agent 协调器
- [x] `agent/parallel_coordinator.rs` — 文件锁 + 依赖排序 + 进度广播

### Bug 检测
- [x] `performance/bug_detector.rs` — CacheTracker 数据驱动的自学习检测

### LSP 引擎
- [x] `lsp_engine.rs` — 5 种语言服务器 + JSON-RPC 响应流解析

### 全链路缓存接入 (CLI → Server/Enterprise → DeepSeek)
- [x] **CLI remote 模式**: `run_remote_session()` + `GrpcClient`
- [x] **gRPC handler**: `execute_agent_turn_cached()` + `GrpcCacheRegistry(PrefixSnapshot)`
- [x] **REST handler**: `execute_agent_turn_cached()` + `SessionCacheRegistry(PrefixSnapshot)`
- [x] **Enterprise handler**: `EnterpriseServerState.cache_registry` + PrefixSnapshot 持久化

### Docker + CI + E2E
- [x] `Dockerfile` (生产构建)
- [x] `docker-compose.yml` (含 llama.cpp 侧车 + `--cache-type-k f16`)
- [x] `.github/workflows/ci.yml`
- [x] `tests/carpai_e2e_main.rs` (4 条 E2E 链路)
- [x] `benches/performance_baseline.rs` (5 组 benchmark)

### VS Code 扩展
- [x] `extensions/carpai-vscode/` — 70 行 ghost text 补全扩展

### 根 crate re-export 桥接
- [x] `pub use carpai_core::completion as code_completion;`
- [x] `pub use carpai_core::tools as core_tools;`

### 死代码清理
- [x] 删除 `update.rs`、`rule_reviewer.rs`
- [x] 移除 `crdt`、`import`、`external`、`subscription_catalog` 声明
- [x] CarpAI-GIT: git worktree, `git merge master` 自动同步

---

## ⚠️ 当前状态

| 指标 | 值 |
|------|-----|
| `cargo check -p carpai-core` | 26 errors, 7 warnings |
| `cargo check -p carpai-server` | 未验证 |
| 需要本地执行 | 编译修复 → Docker build → 测试运行 |

### 已知编译错误 (26 个)

主要集中在以下文件:
- `agent_loop.rs` — ContentBlock::Text 构造函数、ChatMessage 字段
- `cache_health.rs` — 重复 impl 块
- `lsp_engine.rs` — borrow 问题
- `parallel_coordinator.rs` — AgentRunner trait bound
- `bug_detector.rs` — f64 比较
- `local_memory_backend.rs` — double borrow

---

## 📋 待执行 (本地)

```powershell
# 1. 编译修复 (建议先用 Python 脚本批量替换 agent_loop.rs 中的模式)
cd d:\studying\Codecargo\CarpAI
python -c "
import re
for f in ['crates/carpai-core/src/agent_loop.rs']:
    with open(f) as fh: c = fh.read()
    c = re.sub(r'ContentBlock::Text\((\w+)\.to_string\(\)\)', r'ContentBlock::Text { text: \1.to_string() }', c)
    c = re.sub(r', tool_calls: None,', ',', c)
    with open(f, 'w') as fh: fh.write(c)
"

# 2. 编译验证
cargo check -p carpai-core
cargo check -p carpai-server

# 3. 测试
cargo test -p carpai-core --lib
cargo bench --bench performance_baseline

# 4. Docker 验证
docker build -t carpai/server .

# 5. 同步 CarpAI-GIT
cd ../CarpAI-GIT && git merge master --ff-only
```
