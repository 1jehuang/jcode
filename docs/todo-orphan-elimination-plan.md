# CarpAI TODO + 孤儿消除计划 (2026-06-07)

> 当前状态: 440+ TODO → 已修复 45 个 BLOCKING 项, 剩余 ~400 项分类后执行批量清理

---

## 一、5 步走 TODO 修复计划

### Step 1: 批量删除工具占位符 (213 → 25)

**目标**: 删除 `src/tool/` 中仅含 "TODO: Implement xxx functionality" 的占位文件，保留 25 个已实现工具

**操作**: 识别并删除 ~188 个纯占位工具文件

**验证**: `cargo check --lib` 零错误

### Step 2: 删除 enterprise 重复占位符 (13 文件)

**目标**: `src/enterprise/` 中 13 个与 `crates/carpai-server/src/enterprise/` 重复的占位模块

**操作**: 删除 `src/enterprise/vm_inference.rs` 等 13 个文件

**验证**: 所有 enterprise 功能通过 `crates/carpai-server` 访问

### Step 3: 实现 P0 安全/阻塞 TODO (3 项)

| 项 | 文件 | 修复内容 |
|----|------|---------|
| API Key 验证 | `src/auth/api_key.rs:42` | 从数据库/api_keys 表加载真实 key |
| JWT 密钥 | `carpai-server/src/auth/jwt.rs:87` | ✅ 已修复(debug=fallback, release=panic) |
| 多租户 JWT 提取 | `carpai-server/src/enterprise/multi_tenant.rs:140` | ✅ 已实现 X-Tenant-ID header 提取 |

### Step 4: 添加 OpenAPI 支持 + gRPC 存根清理

**目标**: REST API 添加 OpenAPI 3.0 文档生成

| 项 | 操作 |
|----|------|
| 添加 `utoipa` 依赖 | Cargo.toml + workspace deps |
| 标注 REST 端点 | `crates/carpai-server/src/api/rest_api.rs` |
| 清理旧 grpc 存根 | 30 个 AST 分析方法是高级 IDE 功能，标记为 `[advanced-ide]` feature gate |

### Step 5: 接线 CLI + 可观测性 TODO (15 项)

| 项 | 操作 |
|----|------|
| `cli/management_commands.rs` update/version | 接入 `carpai-update-core` crate |
| `cli/p2_commands.rs` 持久化 | 接入 `carpai-session-persist` |
| `cli/session_resume.rs` 会话恢复 | 从 session store 加载消息历史 |
| `hooks/git_hooks.rs` pre-commit | 运行 cargo check + fmt |
| `observability/tracing.rs` OTLP | 接入 `opentelemetry-otlp` |

---

## 二、3 步走孤儿模块消除计划

### Step 1: 接线 analysis 孤儿 → 评分引擎

| 模块 | 接入点 |
|------|--------|
| `browser_test.rs` | 作为 `ScoreType::FrontendVisual` 的路由检测器 |
| `e2e_acceptance.rs` | 作为 `ScoreType::FullStack` 的 5 层验收引擎 |

### Step 2: 接线 workspace 孤儿 → feature gate

| Crate | 方式 |
|-------|------|
| `parallax-worker` | 加入 `[features].distributed` |
| `carpai-rag` | 加入 `[features].embeddings` |
| `carpai-core-types` | 加入 `carpai-runtime-types` 依赖链 |

### Step 3: 文档标记剩余孤儿

| 模块 | 说明 |
|------|------|
| `skill_gen.rs` | CLI `GenSkills` 命令使用的工具 |
| `frontend_scorer.rs` | 间接通过 `scoring.rs` 的 `FullStack` 模式调用 |
| `carpai-p2-features` | WIP，标记为 `[alpha]` |
| `carpai-hooks` | WIP，标记为 `[alpha]` |

---

## 三、OpenAPI 支持状态

| 能力 | 状态 |
|------|:--:|
| **gRPC** (protobuf) | ✅ 完整 (5 服务, 17 方法) |
| **REST** (axum) | ✅ 端点实现 |
| **OpenAPI 3.0** | ❌ 需添加 `utoipa` crate |
| **Swagger UI** | ❌ 依赖 OpenAPI 生成 |

**计划**: Step 4 中添加 `utoipa` + `utoipa-swagger-ui` 到 workspace deps，在 `rest_api.rs` 中用 `#[utoipa::path(...)]` 标注端点。

---

## 执行状态

| 步骤 | 状态 | 详情 |
|------|:--:|------|
| Step 1: 删除工具占位符 | ⏳ | 准备执行 |
| Step 2: 删除 enterprise 占位符 | ⏳ | 准备执行 |
| Step 3: P0 安全修复 | ✅ | JWT + 多租户已完成 |
| Step 4: OpenAPI + gRPC 清理 | ⏳ | uatiopa 待添加 |
| Step 5: CLI 接线 | ⏳ | 待执行 |
| 孤儿 Step 1: analysis 接线 | ⏳ | 待执行 |
| 孤儿 Step 2: workspace 接线 | ⏳ | 待执行 |
| 孤儿 Step 3: 文档标记 | ⏳ | 待执行 |
