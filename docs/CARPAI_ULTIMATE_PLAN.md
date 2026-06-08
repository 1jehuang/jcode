# CarpAI 终极架构行动方案

> 目标: CarpAI 自成一整套代码，消化 Lapce，贡献走 dscarp-lapce 通道

---

## 目录结构

```
d:\studying\Codecargo\CarpAI\
│
├── Cargo.toml                    # workspace, 统一管理全部
├── src/                          # Agent 核心引擎
├── crates/
│   │
│   ├── [已有, 稳定]
│   ├── carpai-server/            # gRPC+REST 后端
│   ├── carpai-cli/               # CLI/TUI (254文件)
│   ├── carpai-enterprise/        # 多租户/审计/合规
│   ├── carpai-core/              # 业务逻辑
│   ├── carpai-lsp/               # LSP 客户端
│   └── ... (70+ 个业务 crate)
│   │
│   ├── [🆕 Step 1] carpai-grpc-client/
│   │   ├── src/lib.rs            # JoyCodeService 51方法 Rust SDK
│   │   └── Cargo.toml
│   │
│   ├── [🆕 Step 2-3] carpai-desk/
│   │   ├── Cargo.toml            # 桌面端 workspace
│   │   ├── main.rs               # 桌面入口
│   │   │
│   │   ├── carpai-editor/        # ← 原 lapce-core, 编辑器核心
│   │   │   ├── Cargo.toml        # [package] name = "carpai-editor"
│   │   │   └── src/
│   │   │
│   │   ├── carpai-ui/            # ← 原 lapce-app, 桌面 UI
│   │   │   ├── Cargo.toml        # [package] name = "carpai-ui"
│   │   │   └── src/
│   │   │
│   │   ├── carpai-lsp-proxy/     # ← 原 lapce-proxy, LSP 代理
│   │   │   ├── Cargo.toml        # [package] name = "carpai-lsp-proxy"
│   │   │   └── src/
│   │   │
│   │   ├── carpai-rpc/           # ← 原 lapce-rpc, RPC 层
│   │   │   ├── Cargo.toml        # [package] name = "carpai-rpc"
│   │   │   └── src/
│   │   │
│   │   ├── carpai-ai-panel/      # 🆕 AI 对话面板 (CarpAI 独有)
│   │   │   ├── Cargo.toml
│   │   │   └── src/
│   │   │       ├── chat_view.rs      # 对话视图
│   │   │       ├── inline_hint.rs    # 内联补全提示
│   │   │       ├── perf_panel.rs     # 12指标面板
│   │   │       ├── deploy_view.rs    # Moso 远程部署
│   │   │       └── mod.rs
│   │   │
│   │   └── carpai-plugin-protocol/  # 🆕 插件协议
│   │       ├── Cargo.toml
│   │       └── src/lib.rs           # Plugin trait 定义
│   │
│   └── [🔴 废弃] carpai-desktop/     # 旧 wgpu 自绘 (14K行)
│        移入 archive/ 或删除
```

---

## 七步执行计划

### Step 1: carpai-grpc-client SDK

> **优先级**: P0 | **可立即执行** | **不依赖 Lapce 代码**

| # | 操作 | 内容 |
|---|------|------|
| 1.1 | 创建 `crates/carpai-grpc-client/` | `cargo init --lib` |
| 1.2 | 添加依赖 | `tonic`, `prost`, `tokio` |
| 1.3 | 封装 51 个 RPC 方法 | `channels()`, `code_lens()`, `goto_definition()`, ... |
| 1.4 | 注册到 workspace | 更新根 `Cargo.toml` |
| 1.5 | 验证 | `cargo build -p carpai-grpc-client` |

---

### Step 2: 复制 Lapce 代码到 carpai-desk

> **优先级**: P0 | **需要 dscarp-lapce 本地代码**

| # | 操作 | 内容 |
|---|------|------|
| 2.1 | 创建目录 | `crates/carpai-desk/` |
| 2.2 | 复制 4 个 Lapce 子 crate | `dscarp-lapce/lapce-core` → `carpai-editor/` |
| | | `dscarp-lapce/lapce-app` → `carpai-ui/` |
| | | `dscarp-lapce/lapce-proxy` → `carpai-lsp-proxy/` |
| | | `dscarp-lapce/lapce-rpc` → `carpai-rpc/` |
| 2.3 | 复制 Lapce 依赖 | glyphon, wgpu, winit, xi-rope, etc. |

---

### Step 3: 重命名 (Lapce → CarpAI)

> **优先级**: P0 | **关键步骤**

| # | 操作 | 搜索→替换 |
|---|------|---------|
| 3.1 | `Cargo.toml` 包名 | `name = "lapce-core"` → `"carpai-editor"` |
| 3.2 | 源码引用 | `use lapce_core::` → `use carpai_editor::` |
| 3.3 | 内部路径 | `lapce-core/` → `carpai-editor/` |
| 3.4 | 二进制文件名 | `lapce` → `carpai-desk` |
| 3.5 | 注册 workspace | 根 `Cargo.toml` 添加 6 个新 crate |

---

### Step 4: 创建 AI 插件面板

> **优先级**: P1 | **CarpAI 独有价值**

| # | 操作 | 内容 |
|---|------|------|
| 4.1 | `carpai-ai-panel/src/chat_view.rs` | AI 对话面板 (Ctrl+J) |
| 4.2 | `carpai-ai-panel/src/inline_hint.rs` | 内联补全 (ctrl+K) |
| 4.3 | `carpai-ai-panel/src/perf_panel.rs` | 12指标性能面板 |
| 4.4 | `carpai-ai-panel/src/deploy_view.rs` | Moso 远程部署面板 |
| 4.5 | 注册插件 | `carpai-plugin-protocol` trait |

---

### Step 5: 深度集成 (CarpAI + 编辑器)

> **优先级**: P1

| # | 操作 | 内容 |
|---|------|------|
| 5.1 | Ctrl+K → 内联补全 | 调用 JoyCodeService.ChatCompletion |
| 5.2 | Ctrl+Shift+R → AI 重构 | 调用 RefactorHandler 5操作 |
| 5.3 | Ctrl+Shift+D → AI 调试 | 调用 detect_errors + quick_fix |
| 5.4 | 状态栏显示 | CarpAI 连接状态 + 12指标摘要 |
| 5.5 | `cargo build --workspace` | 全量编译验证 |

---

### Step 6: jcode 名称清理

> **优先级**: P2 | **全局搜索替换**

| # | 操作 | 范围 |
|---|------|------|
| 6.1 | `jcode::` → `carpai::` | `src/` + `crates/` |
| 6.2 | `jcode-*` crate → `carpai-*` | `Cargo.toml` |
| 6.3 | `joy_code` → `carpai_ide` | gRPC proto |
| 6.4 | `JoyCodeService` → `CarpaiIdeService` | gRPC 服务 |
| 6.5 | 注释/文档中的 jcode | `docs/` + 注释 |

---

### Step 7: 废弃旧 carpai-desktop

> **优先级**: P2

| # | 操作 |
|---|------|
| 7.1 | 移动 `crates/carpai-desktop/` → `archive/carpai-desktop-wgpu/` |
| 7.2 | 从 workspace 移除 |
| 7.3 | 更新文档引用到 `carpai-desk` |

---

## 可立即执行步骤

| Step | 可执行性 | 原因 |
|:--:|:--:|------|
| Step 1 (gRPC SDK) | ✅ 立即可 | 纯 CarpAI 代码，无外部依赖 |
| Step 2 (复制代码) | ✅ 立即可 | dscarp-lapce 已在本地 |
| Step 3 (重命名) | ✅ 立即可 | 批量搜索替换 |
| Step 4-5 (AI集成) | ⏳ 后续 | 需要先完成 Step 2-3 |
| Step 6 (jcode清理) | ⏳ 后续 | 影响面大，需单独批次 |
| Step 7 (废弃旧版) | ⏳ 后续 | 等 carpai-desk 稳定 |

---

## 验证矩阵

```bash
# Step 1: SDK 编译
cargo check -p carpai-grpc-client

# Step 3: 重命名后编译
cargo check -p carpai-editor -p carpai-ui -p carpai-lsp-proxy -p carpai-rpc

# Step 5: 全量编译
cargo build --workspace

# Step 6: jcode 清理后验证
cargo check --workspace
```
