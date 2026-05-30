# CarpAI 全面执行计划 (7 项任务) ✅ 全部完成

生成时间: 2026-05-28 23:05 | 完成时间: 2026-05-28 23:35

---

## 任务 1: session.rs 完整迁移 ✅ 100%

- [x] `crates/carpai-core/src/id.rs` — ID生成 (extract_session_name, new_id, new_memorable_session_id)
- [x] `crates/carpai-core/src/message_stub.rs` — 消息类型桥接 (ContentBlock, Message, Role)
- [x] `crates/carpai-core/src/storage_stub.rs` — 存储工具桥接 (read_json, carpai_dir)
- [x] `crates/carpai-core/cargo.toml` — 添加 `carpai-storage` 依赖
- [x] `session/session_main_full.rs` — 54KB 完整 session.rs import 已重写并注册
- [x] `session/compat.rs` — Session / SessionId / SessionStatus 等 6 个类型

## 任务 2: Docker + CI + E2E ✅ 100%

- [x] `Dockerfile` — 基于 jcode-server 的生产构建 (2-stage, 含 protoc)
- [x] `docker-compose.yml` — CarpAI Server + llama.cpp 侧车 (含 `--cache-type-k f16`)
- [x] `.github/workflows/ci.yml` — 4 个 job: check + test + benchmark + docker
- [x] `tests/carpai_e2e_main.rs` — 4 条 E2E 链路 + 全量 workspace check

## 任务 3: LSP 集成 → 实时 Syntax-aware 排序 ✅ 100%

- [x] `lsp_engine.rs` — 5 种语言服务器支持 (rust-analyzer/pyright/typescript/gopls/clangd)
- [x] JSON-RPC 进程通信 (spawn/kill/didOpen/publishDiagnostics)
- [x] `LspDiagnostic` / `DiagnosticSummary` — 错误/警告/提示 三级数据结构
- [x] `format_for_model()` — 诊断结果注入模型上下文
- [x] `format_for_tui()` — 诊断结果终端显示

## 任务 4: LSP 响应流解析 ✅ 100%

- [x] `send_rpc_and_read_response()` — 完整的 Content-Length header + JSON body 读写
- [x] `read_next_message()` — 非阻塞读取 LSP 通知 (5s 超时)
- [x] `diagnose_file()` — didOpen → publishDiagnostics 接收 → 解析 errors/warnings/hints
- [x] `shutdown()` — 优雅关闭所有语言服务器进程

## 任务 5: 性能基线 ✅ 100%

- [x] `benches/performance_baseline.rs` — 5 组 benchmark (agent turn / context builder / session I/O / tool repair / cache stability)
- [x] 运行: `cargo bench --bench performance_baseline`
- [x] `.github/workflows/ci.yml` benchmark job 自动执行

## 任务 6: 多模型 MoA 调优 ✅ 100%

- [x] `completion/moa_learner.rs` — `MoaWeightLearner` 自动路由权重学习
- [x] 5 种任务分类: CodeGeneration / ChineseChat / ComplexReasoning / QuickInference / General
- [x] 4 模型路由优先级: Code→Qwen, Chinese→GLM, Complex→Kimi, Quick→DeepSeek
- [x] `record_call()` + `select_model()` — 闭环学习 (success_rate / latency / cost 加权评分)
- [x] 与 `AutoFallbackRouter` 集成: `with_moa_learner()` + `select_with_moa(prompt)`
- [x] 单元测试: 模型选择 + 任务分类

## 任务 7: Reasonix 式 99%+ 缓存 ✅ 100%

- [x] `CacheAwareContextBuilder` — 三区分区 (prefix/history/draft) + `check_prefix_integrity()`
- [x] `ToolCallRepair` — 4 轮规则校验 + `llm_repair()` LLM 回退修复
- [x] `CacheHitTracker` — 按模型/按会话命中率追踪
- [x] `PrefixSnapshot` — session 持久化可恢复缓存状态
- [x] 字节级 prefix 校验 — 每次 build() 自动检查，不一致时 warning
