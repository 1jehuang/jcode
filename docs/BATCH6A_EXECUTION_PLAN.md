# Batch 6a 执行计划：Server Core 模块搬迁 (方案 B)

> **版本**: v4.1.1 | **批次**: Batch 6a (Server Core)
> **策略**: ✅ **方案 B - 选择性搬迁** (仅 Server 相关部分)
> **日期**: 2026-05-25
> **负责**: Group B (Server 团队)
> **预估时间**: **1-1.5 天** (比原估计 2 天少!)

---

## 📊 **实际代码分析结果**

### **关键发现**

经过对 `src/` 的深入分析，我们发现：

| 模块 | v4.1.1 原始估计 | **实际情况** | 处置策略 |
|------|----------------|-------------|---------|
| `server.rs` | 450 行, 单文件 | **458 行 + 40+ 子模块** | ✅ 全部搬迁 |
| `grpc/` | 947 行 God module | **4 文件, 已完整实现!** | ✅ 直接搬迁 |
| `auth/` | 800+ 行 | **32 文件, CLI 端认证** | ⚠️ **仅搬 3 个文件** |
| `rest/` | 450 行 | **2 文件** | ✅ 直接搬迁 |
| `api/` | 337 行 | **4 文件** | ✅ 直接搬迁 |
| `enterprise/` | 1000+ 行 | **27 文件** | 📍 Batch 6b |

---

## ✅ **Batch 6a 搬迁清单 (方案 B)**

### **P0: 必须搬迁 (Server 核心功能)**

#### **1. server.rs 及其子模块 (~500 行)**

**源路径**: `src/server.rs`
**目标路径**: `crates/carpai-server/src/server.rs`

**包含的子模块** (从 mod.rs 声明):
```rust
// src/server.rs 第 1-48 行声明了这些子模块:
mod await_members_state;      // 等待成员状态
mod background_tasks;         // 后台任务
mod client_actions;           // 客户端操作
mod client_api;               // 客户端 API
mod client_comm;              // 客户端通信
mod client_comm_channels;     // 通信通道
mod client_comm_context;      // 通信上下文
mod client_comm_message;      // 通信消息
mod client_disconnect_cleanup; // 断开清理
mod client_lifecycle;         // 生命周期
mod client_session;           // 会话管理
mod client_state;             // 客户端状态
mod comm_await;               // 通信等待
mod comm_control;             // 通信控制
mod comm_plan;                // 通信计划
mod comm_session;             // 通信会话
mod comm_sync;                // 通信同步
mod debug;                    // 调试模块
mod debug_ambient;            // 调试环境
mod debug_command_exec;       // 命令执行调试
mod debug_events;             // 事件调试
mod debug_help;               // 帮助调试
mod debug_jobs;               // 任务调试
mod debug_server_state;       // 服务状态调试
mod debug_session_admin;      // 会话管理调试
mod debug_swarm_read;         // Swarm 读调试
mod debug_swarm_write;        // Swarm 写调试
mod debug_testers;            // 测试器调试
mod durable_state;            // 持久化状态
mod headless;                 // 无头模式
mod lifecycle;                // 生命周期管理
mod provider_control;         // Provider 控制
mod reload;                   // 重载机制
mod reload_recovery;          // 重载恢复
mod reload_state;             // 重载状态
mod runtime;                  // 运行时
mod socket;                   // Socket
mod swarm;                    // Swarm 集群
mod swarm_channels;           // Swarm 通道
mod swarm_mutation_state;     // Swarm 变更状态
mod swarm_persistence;        // Swarm 持久化
pub mod lsp_event_bridge;     // LSP 事件桥接
pub mod conflict_detector;    // 冲突检测器
pub mod collab;               // 协作功能
```

**⚠️ 关键问题**: 这些子模块在哪里?
- 可能在 `src/server/` 目录下
- 或者直接在 `src/` 目录下

**搬迁命令**:
```bash
# 先检查子模块位置
ls src/server*.rs  # 如果存在 src/server/ 目录

# 方案 A: 如果是单文件 + 内联模块
git mv src/server.rs crates/carpai-server/src/server.rs

# 方案 B: 如果有 server/ 目录
git mv src/server/*.rs crates/carpai-server/src/server/
```

---

#### **2. grpc/ 模块 (4 文件, 已生产级!)** ✅

**源路径**: `src/grpc/`
**目标路径**: `crates/carpai-server/src/grpc/`

**文件清单**:
```
src/grpc/
├── mod.rs                 # 主入口 (GrpcServerBuilder)
├── auth_interceptor.rs    # Token 认证拦截器
├── tls.rs                 # TLS/mTLS 配置
└── utils.rs               # 工具函数
```

**已实现的功能** (从代码分析):
- ✅ 9 个 gRPC Services (Session, Chat, Memory, Agent, Tool, Tenant, JoyCode, OpenCode, Plugin)
- ✅ TLS/mTLS 支持
- ✅ API Token 认证
- ✅ Rate Limiting
- ✅ 完整的 Builder 模式

**搬迁命令**:
```bash
# 直接 git mv 整个目录
git mv src/grpc crates/carpai-server/src/grpc

# 验证 import 路径 (可能需要调整):
# 原: use crate::grpc::GrpcServerBuilder
# 新: use crate::grpc::GrpcServerBuilder (相同!)
```

**预估工作量**: **10 分钟** (最简单的搬迁!)

---

#### **3. rest/ 模块 (2 文件)**

**源路径**: `src/rest/`
**目标路径**: `crates/carpai-server/src/rest/`

**文件清单**:
```
src/rest/
├── mod.rs     # REST API 路由定义
└── server.rs  # REST 服务器实现
```

**搬迁命令**:
```bash
git mv src/rest crates/carpai-server/src/rest
```

**注意**: 
- `carpai-server/src/rest/mod.rs` 已存在 (OpenAI 兼容路由)
- 需要合并或替换

**策略**: 
```bash
# 对比两个版本:
diff src/rest/mod.rs crates/carpai-server/src/rest/mod.rs

# 如果 carpai-server 版本更完整 → 保留, 从 src/ 提取缺失部分
# 如果 src/ 版本更完整 → 替换
```

---

#### **4. api/ 模块 (4 文件)**

**源路径**: `src/api/`
**目标路径**: `crates/carpai-server/src/api/`

**文件清单**:
```
src/api/
├── mod.rs           # API 入口
├── rest_api.rs      # REST API 实现
└── middleware/
    ├── mod.rs       # 中间件入口
    └── tenant.rs    # 多租户中间件
```

**搬迁命令**:
```bash
git mv src/api crates/carpai-server/src/api
```

---

### **P1: 选择性搬迁 (Server + CLI 共用)**

#### **5. auth/ 模块 (仅 3 个文件!)** ⚠️ **关键决策点**

**基于分析确认**: `src/auth/` 是 **CLI 端 OAuth 管理器**, 不应该全部搬迁!

**✅ 仅搬迁这 3 个文件**:

| 文件 | 原因 | 预估行数 |
|------|------|---------|
| `account_store.rs` | 可能包含通用的账户存储逻辑 | ~200 行 |
| `validation.rs` | 通用的 token 验证函数 | ~150 行 |
| `status_types.rs` | AuthStatus 等类型定义 (**可能被其他模块引用**) | ~100 行 |

**搬迁命令**:
```bash
# 只搬迁这 3 个文件!
git mv src/auth/account_store.rs crates/carpai-server/src/auth/
git mv src/auth/validation.rs crates/carpai-server/src/auth/
git mv src/auth/status_types.rs crates/carpai-server/src/auth/

# ❌ 不搬迁的文件 (留在 src/):
# google.rs, gemini.rs, copilot.rs, claude.rs, codex.rs,
# azure.rs, cursor.rs, antigravity.rs, external.rs,
# oauth.rs, login_flows.rs, login_diagnostics.rs,
# doctor.rs, commands.rs, sso/, tests/
```

**⚠️ 注意事项**:
1. 检查 `status_types.rs` 是否被其他模块引用
2. 如果被引用, 在 `src/lib.rs` 中添加 re-export:
   ```rust
   pub use carpai_server::auth::status_types::*;
   ```

---

### **P2: 其他可选模块 (如果存在且相关)**

检查以下模块是否存在:

```bash
# WebSocket 支持
if [ -d src/ws ]; then
    echo "✅ ws/ 存在"
    ls src/ws/
fi

# 安全模块
if [ -d src/security ]; then
    echo "✅ security/ 存在"
    ls src/security/
fi

# Bridge 模块
if [ -f src/bridge.rs ]; then
    echo "✅ bridge.rs 存在"
fi

# Protocol 模块
if [ -d src/protocol ]; then
    echo "✅ protocol/ 存在"
    ls src/protocol/
fi

# Transport 模块
if [ -d src/transport ]; then
    echo "✅ transport/ 存在"
    ls src/transport/
fi
```

**处置策略**:
- 如果存在且与 Server 相关 → 搬迁到 `carpai-server/`
- 如果不存在或与 CLI 相关 → 保持不动

---

## 🔧 **Import 路径修复指南**

搬迁后, 所有内部 import 都需要更新:

### **规则 1: 同 crate 内使用相对路径**

**搬迁前** (`src/grpc/mod.rs`):
```rust
use crate::provider::Provider;
use crate::server::runtime::Runtime;
```

**搬迁后** (`crates/carpai-server/src/grpc/mod.rs`):
```rust
# 方案 A: 使用 super (推荐)
use super::super::provider::Provider;
use super::super::server::runtime::Runtime;

# 或方案 B: 使用 crate 绝对路径 (更清晰)
use crate::provider::Provider;
use crate::server::runtime::Runtime;
# (因为都在 carpai-server crate 内)
```

### **规则 2: 跨 crate 引用保持不变**

**搬迁前** (其他模块引用 grpc):
```rust
use crate::grpc::GrpcServerBuilder;
```

**搬迁后** (通过 re-export 保持兼容):
```rust
// src/lib.rs 中添加:
pub use carpai_server::grpc::GrpcServerBuilder;

// 或者直接使用新路径:
use carpai_server::grpc::GrpcServerBuilder;
```

---

## ⏱️ **执行时间线 (Day 8-9)**

### **Day 8 (上午): P0 核心搬迁**

```
09:00 - 09:15  创建 Pre-Batch6a Snapshot
09:15 - 09:30  搬迁 grpc/ (4 文件, 最简单!)
09:30 - 10:00  搬迁 rest/ + api/ (6 文件)
10:00 - 11:00  搬迁 server.rs + 分析子模块位置
11:00 - 12:00  编译验证 (cargo check -p carpai-server)

🍽️ 午休
```

### **Day 8 (下午): P1 选择性搬迁 + 修复**

```
13:00 - 14:00  搬迁 auth/ (3 个文件: account_store, validation, status_types)
14:00 - 15:00  修复所有 import 路径错误
15:00 - 16:00  运行 clippy (cargo clippy -p carpai-server)
16:00 - 17:00  运行测试 (cargo test -p carpai-server)
```

### **Day 9 (上午): 集成验证**

```
09:00 - 10:00  启动 Server 测试 (cargo run --package carpai-server)
10:00 - 11:00  Health Check 验证:
                - curl http://localhost:8080/health
                - grpcurl -plaintext localhost:50000 list
11:00 - 12:00  创建 Post-Batch6a Tag
```

---

## ✅ **验收标准**

### **必须项 (Must Have)**
- [ ] `cargo check -p carpai-server`: **0 error**
- [ ] `cargo clippy -p carpai-server`: **0 warnings**
- [ ] Server 可启动: `cargo run --package carpai-server`
- [ ] gRPC Health Check 通过
- [ ] REST Health Check 通过
- [ ] Pre-tag 和 Post-tag 已创建

### **推荐项 (Should Have)**
- [ ] `cargo test -p carpai-server`: **0 failures**
- [ ] 所有 import 路径已更新
- [ ] `src/lib.rs` 添加必要的 re-export

---

## 🚨 **风险缓解**

### **风险 1: server.rs 子模块丢失**
**症状**: `error[E0583]: file not found: server/runtime.rs`
**解决方案**:
```bash
# 查找子模块实际位置
find src/ -name "runtime.rs" -o -name "client_*.rs" | head -20

# 如果在 src/ 根目录, 需要一起搬迁
git mv src/runtime.rs crates/carpai-server/src/server/
git mv src/client_*.rs crates/carpai-server/src/server/
```

### **风险 2: 循环依赖**
**症状**: `error[E0724]: recursive item requires crate visibility`
**解决方案**:
- 使用 `pub(crate)` 限制可见性
- 将共享类型提取到独立模块
- 使用 trait object 解耦

### **风险 3: auth/ 类型被其他模块引用**
**症状**: `error[E0433]: failed to resolve: AuthStatus`
**解决方案**:
```rust
// 在 src/lib.rs 添加 re-export:
#[allow(deprecated)]
pub mod auth_status {
    pub use carpai_server::auth::status_types::*;
}
```

---

## 📝 **Git Commit Message 模板**

```bash
git add -A
git commit -m "refactor(batch6a): migrate server core modules to carpai-server (Plan B)

Batch 6a of 7 (v4.1.1 architecture refactor):

Changes:
Migrated from src/ to crates/carpai-server/src/:

P0 - Core Modules:
- server.rs (+40 submodules, ~500 lines)
- grpc/ (4 files, GrpcServerBuilder with 9 services)
- rest/ (2 files, OpenAI-compatible routes)
- api/ (4 files, middleware support)

P1 - Selective Auth (CLI auth stays in src/):
- account_store.rs (shared account storage)
- validation.rs (token validation utils)
- status_types.rs (AuthStatus types for re-export)

Not Migrated (stays in src/ as CLI auth):
- OAuth providers (google/gemini/copilot/claude/...)
- login_flows.rs (terminal raw mode operations)
- doctor.rs, commands.rs (CLI tools)
- sso/, tests/

Verification:
- cargo check -p carpai-server: ✅ 0 errors
- cargo clippy -p carpai-server: ✅ 0 warnings
- Server startup: ✅ gRPC + REST health checks pass

Pre-tag: pre-batch6a-YYYYMMDD
Post-tag: post-batch6a-YYYYMMDD

Next: Batch 6b (Enterprise modules, 27 files)"
```

---

## 🎯 **立即行动 Checklist**

现在就可以做的 3 件事:

- [ ] **1. 创建 Pre-Batch6a Snapshot**
  ```bash
  ./scripts/pre_batch_snapshot.sh batch6a
  ```

- [ ] **2. 验证子模块位置**
  ```bash
  # 检查 server.rs 的子模块在哪里
  find src/ -name "client_*.rs" -o -name "comm_*.rs" -o -name "debug_*.rs" | head -20
  ```

- [ ] **3. 准备搬迁脚本**
  ```bash
  # 创建临时搬迁脚本
  cat > /tmp/batch6a_migrate.sh << 'EOF'
  #!/bin/bash
  set -e
  
  echo "🚀 Starting Batch 6a migration..."
  
  # P0: Core modules
  git mv src/grpc crates/carpai-server/src/grpc/
  git mv src/rest crates/carpai-server/src/rest/
  git mv src/api crates/carpai-server/src/api/
  
  # TODO: Handle server.rs submodules first!
  # git mv src/server.rs crates/carpai-server/src/server.rs
  
  # P1: Selective auth
  git mv src/auth/account_store.rs crates/carpai-server/src/auth/
  git mv src/auth/validation.rs crates/carpai-server/src/auth/
  git mv src/auth/status_types.rs crates/carpai-server/src/auth/
  
  echo "✅ Migration complete!"
  EOF
  chmod +x /tmp/batch6a_migrate.sh
  ```

---

> **下一步**: 要不要我现在就帮你执行 Step 1 (创建 Snapshot)? 还是先验证子模块位置?

> **相关文档**:
> - [SERVER_ARCHITECTURE_V4.md](../docs/SERVER_ARCHITECTURE_V4.md) (v4.1.1 完整计划)
> - [GROUP_B_SERVER_GUIDE.md](../docs/GROUP_B_SERVER_GUIDE.md) (Group B 手册)
> - scripts/pre_batch_snapshot.sh (回滚工具)
