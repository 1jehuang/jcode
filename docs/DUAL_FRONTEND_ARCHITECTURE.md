# CarpAI 双前端架构

> CarpAI Server 支持两个前端客户端，共享同一套 gRPC 协议。
> dscarp-lapce 在建，CarpAI 自有前端待恢复开发。

---

## 架构

```
CarpAI 自有前端 ──┐
dscarp-lapce     ──┤── gRPC ──▶ CarpAI Server
                   │             │
                   │             ├── JoyCodeService (51 方法, 100% 激活)
                   │             │     IDE 交互 • 代码质量 • 编辑增强 • 性能缓存 • 协作
                   │             │
                   │             ├── AgentService (ChatCompletion 流式)
                   │             ├── SessionService (CRUD 5 方法)
                   │             ├── ToolService (execute + list)
                   │             ├── HealthService (check + watch)
                   │             └── SkillService (21 SKILL.md)
                   │
                   └── SSH ──▶ 目标服务器 (Moso 远程部署)
```

---

## 两个前端的关系

| | CarpAI 自有前端 | dscarp-lapce |
|------|:--:|:--:|
| 状态 | 暂停 (架构就绪) | 在建 |
| 协议 | JoyCodeService gRPC (51方法) | 同协议 |
| 部署 | `carpai-ui/` 目录 | 独立仓库 |
| SSH Key | `~/.ssh/id_rsa` | `~/.ssh/deepseek_deploy` |
| 默认环境 | staging + dev | production + gpu |

---

## gRPC 服务矩阵

### JoyCodeService — IDE 前端专用 (51 方法, 100% 激活)

| # | 类别 | 数量 | 方法 |
|---|------|:--:|------|
| 1 | LSP 代理 | 8 | goto_definition, find_references, hover_info, document_symbols, workspace_symbols, go_to_type_definition, go_to_implementation, find_implementations |
| 2 | IDE 核心 | 4 | code_lens, semantic_tokens, parse_ast, resolve_symbols |
| 3 | 代码质量 | 6 | analyze_project, code_smells, code_semantics, validate_code, detect_errors, optimize_code |
| 4 | 编辑增强 | 5 | format_code, quick_fix, batch_refactor, infer_types, enforce_style |
| 5 | 性能缓存 | 4 | cache_analysis, invalidate_cache, warmup_cache, incremental_analyze |
| 6 | 协作 | 4 | collaborative_edit, lock_file, get_active_users, find_derived_classes |
| 7 | 多媒体 | 4 | generate_image, analyze_image, analyze_chart, analyze_document |
| 8 | 其他 | 16 | pattern/anti-pattern detection, cross_file_refactor, generate_documentation, review_code_quality, get_performance_stats, subscribe_to_changes, log/session/memory management |

### Agent + Session + Tool + Health + Skill — 通用 AI 服务 (5 服务)

| 服务 | 方法 | 用途 |
|------|------|------|
| AgentService | ChatCompletion(stream), AppendMessage, GetSessionMessages | AI 对话 |
| SessionService | create, get, list, delete, update | 会话管理 |
| ToolService | execute, list | 工具执行 |
| HealthService | check, watch(stream) | 健康检查 |
| SkillService | list | 技能列表 |

---

## 远程部署扩展

```
Client ──gRPC──▶ CarpAI Server ──MCP──▶ Moso (元数据)
  │                                        │
  │  ← DeployPlan                          │  host_config
  │                                        │
  └── SSH ──▶ scp + systemctl ▶ 目标服务器    │  deploy_template
```

---

## 实现文件

| 文件 | 作用 |
|------|------|
| `src/dual_client.rs` | 双客户端管理器 (deepseek-carp + dscarp-lapce) |
| `src/moso_bridge.rs` | MCP→SSH 执行链 |
| `src/deployment.rs` | 远程部署编排器 |
| `mcp-servers/moso/src/server.py` | Moso MCP (5 只读元数据工具) |
| `crates/carpai-server/src/grpc/joycode_handlers.rs` | Phase 1: IDE 核心 |
| `crates/carpai-server/src/grpc/joycode_handlers_p2.rs` | Phase 2: 代码质量 |
| `crates/carpai-server/src/grpc/joycode_handlers_p3.rs` | Phase 3: 编辑增强 |
| `crates/carpai-server/src/grpc/joycode_handlers_p4.rs` | Phase 4: 性能缓存 |
| `crates/carpai-server/src/grpc/grpc/mod.rs` | JoyCodeService (51方法, 100%激活) |
