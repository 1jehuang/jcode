# JoyCodeService — dscarp-lapce IDE 服务激活计划

> `grpc/grpc/mod.rs` 中的 `JoyCodeService` (51个方法) 不是死代码，
> 而是 dscarp-lapce IDE 的服务蓝图。当前状态: 18个已实现, 33个待激活。

---

## 服务总览

```
JoyCodeService (51 方法, 是 Lapce 唯一需要的 gRPC 接口集)
│
├── ✅ 已实现 (18个): LSP 代理 + regex降级 + 默认值
│   ├── goto_definition          → LSP + regex fallback
│   ├── find_references          → LSP + regex fallback
│   ├── hover_info               → LSP + regex fallback
│   ├── document_symbols         → LSP 解析
│   ├── workspace_symbols        → LSP 全局搜索
│   ├── go_to_type_definition    → regex 文件扫描
│   ├── go_to_implementation     → LSP + regex fallback
│   ├── find_implementations     → regex 文件扫描
│   └── log_error/get_logs/...   → 默认空返回
│
├── 🟡 已搭架子 (5个): 返回默认值, 接入了现有工具
│   ├── cross_file_refactor      → cross_file_repair.rs 存在
│   ├── detect_code_smells       → code_smell_detector 存在
│   ├── detect_design_patterns   → default
│   ├── analyze_anti_patterns    → default
│   └── subscribe_to_changes     → mpsc channel 创建了
│
└── 🔴 待激活 (28个): 规划完整, 实现缺失
    ├── [代码分析层] 7个
    │   analyze_project, analyze_code_semantics,
    │   parse_ast, resolve_symbols, infer_types,
    │   validate_code, detect_errors
    │
    ├── [IDE 编辑层] 7个
    │   format_code, code_lens, semantic_tokens,
    │   quick_fix, batch_refactor, collaborative_edit,
    │   lock_file
    │
    ├── [性能/缓存层] 5个
    │   cache_analysis, invalidate_cache,
    │   warmup_cache, get_performance_stats,
    │   incremental_analyze
    │
    ├── [文档/多媒体层] 4个
    │   generate_documentation, generate_image,
    │   analyze_image, analyze_chart,
    │   analyze_document
    │
    ├── [质量/审查层] 3个
    │   optimize_code, review_code_quality,
    │   enforce_style
    │
    └── [协作层] 2个
        get_active_users, find_derived_classes
```

---

## 五阶段激活计划

### Phase 1: IDE 核心交互 (6个) — 让 Lapce 可调试

> 目标: dscarp-lapce 连接后可以显示代码补全、高亮、悬浮信息

| # | 方法 | 实现路径 | 复用组件 |
|---|------|---------|---------|
| 1 | `code_lens` | tree-sitter 统计符号引用次数 + LSP codeLens | `code_intel_tools.rs` |
| 2 | `semantic_tokens` | tree-sitter 解析 → token type 表 | tree-sitter 5语言 |
| 3 | `parse_ast` | tree-sitter parse → 序列化 AST | `code_intel_tools.rs` |
| 4 | `resolve_symbols` | LSP resolve → symbol graph | `carpai-lsp` |
| 5 | `hover_info` | ✅ 已实现 | — |
| 6 | `goto_definition` | ✅ 已实现 | — |

---

### Phase 2: 代码质量辅助 (6个) — 对标 Cursor 代码审查

> 目标: 用户保存文件时自动分析 + 修复建议

| # | 方法 | 实现路径 | 复用组件 |
|---|------|---------|---------|
| 7 | `analyze_project` | 全项目 tree-sitter AST + code_intel 综合报告 | `code_intel_tools.rs` 5工具 |
| 8 | `detect_code_smells` | 🟡 已有 `code_smell_detector` → 接线完成 | `code_smell_detector` 13种 |
| 9 | `analyze_code_semantics` | LSP semantic tokens + dependency graph | `carpai-lsp` |
| 10 | `validate_code` | cargo check + clippy 包装 | `carpai-micro-ci` |
| 11 | `detect_errors` | cargo check 输出解析 → 结构化 | `scoring.rs` |
| 12 | `optimize_code` | ⏳ LLM 推理 (未来) — 先用 perf_patterns 建议 | Claude perf模式 |

---

### Phase 3: 代码编辑增强 (5个) — 对标 Cursor 编辑

> 目标: 补全、格式化、快速修复一键触发

| # | 方法 | 实现路径 | 复用组件 |
|---|------|---------|---------|
| 13 | `format_code` | cargo fmt / prettier / gofmt 包装 | system command |
| 14 | `quick_fix` | cargo fix 包装 + clippy --fix | `carpai-micro-ci` |
| 15 | `batch_refactor` | AST 重构连环调用 | `refactor_handlers.rs` 5操作 |
| 16 | `infer_types` | ⏳ LLM + tree-sitter 推断 (未来) | — |
| 17 | `enforce_style` | cargo fmt --check + clippy lint 包装 | `carpai-micro-ci` |

---

### Phase 4: 性能与缓存 (5个) — 大项目性能

> 目标: 25万行项目秒级响应

| # | 方法 | 实现路径 | 复用组件 |
|---|------|---------|---------|
| 18 | `cache_analysis` | KV Cache 持久化 | `cache_aware.rs` |
| 19 | `invalidate_cache` | 文件变更 → 清除缓存 | `incremental_index.rs` |
| 20 | `warmup_cache` | 项目启动时预加载 | `PrefetchPipeline` |
| 21 | `get_performance_stats` | 🟢 已有 12指标 → 直接返回 | `performance_wiring.rs` |
| 22 | `incremental_analyze` | 增量索引结果查询 | `incremental_index.rs` |

---

### Phase 5: 协作与高级 (6个) — 远期愿景

> 目标: 多人协作、文档生成、媒体分析

| # | 方法 | 实现路径 | 优先级 |
|---|------|---------|:--:|
| 23 | `collaborative_edit` | CRDT / OT 冲突解决 | 低 |
| 24 | `lock_file` | Session-based file locking | 中 |
| 25 | `get_active_users` | Tenant 内在线用户 | 中 |
| 26 | `find_derived_classes` | 继承链分析 | 中 |
| 27 | `generate_documentation` | LLM 代码→文档 | 低 |
| 28 | multimedia 4个 | `generate_image/analyze_image/analyze_chart/analyze_document` | 低 (已有 carpai-media crate) |

---

## 执行进度

| Phase | 方法数 | 状态 | dscarp-lapce 收益 |
|:--:|:--:|:--:|------|
| Phase 1 | 6 | ⏳ 待实施 | 代码补全、高亮、跳转 → IDE 可用 |
| Phase 2 | 6 | ⏳ 待实施 | 质量审查、错误检测 → 对标 Cursor |
| Phase 3 | 5 | ⏳ 待实施 | 格式化、快速修复 → 编辑体验 |
| Phase 4 | 5 | ⏳ 待实施 | 大项目秒级响应 |
| Phase 5 | 6 | 远期 | 协作、文档生成 |

> **Phase 1+2 完成后 (12/28 = 43%)，dscarp-lapce 即可获得对标 Cursor 的基础 IDE 体验。**
