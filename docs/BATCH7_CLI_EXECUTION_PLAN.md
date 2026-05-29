# Batch 7 执行计划：CLI/TUI 模块搬迁 (CLI Team 专属)

> **版本**: v4.1.1 | **批次**: Batch 7 (CLI 专属)
> **团队**: CLI/TUI Team (小组 2) | **状态**: 🚨 **规模远超预期!**
> **日期**: 2026-05-25
> **实际代码量**: **260+ 文件** (vs 估计 30 模块!)

---

## ⚠️ **重大发现：工作量严重低估**

### **实际 vs 估计对比**

| 维度 | v4.1.1 原估计 | **实际情况** | 修正系数 |
|------|--------------|-------------|---------|
| CLI 模块数 | ~15 个 | **60+ 文件** | **×4** |
| TUI 模块数 | ~15 个 | **200+ 文件** | **×13** |
| 总文件数 | ~30 个 | **260+ 文件** | **×9** |
| 预估时间 | 1.5-2 天 | **5-7 天** | **×3** |
| 代码行数 | ~2000 行 | **~30000+ 行** | **×15** |

---

## 📊 **详细模块清单**

### **Part A: src/cli/ (~60 文件)**

#### **A1: 核心命令系统 (P0 - 必须搬迁)**

```
src/cli/
├── mod.rs                    # 入口 (40+ 模块声明)
├── args.rs                   # 命令行参数解析
├── commands.rs               # 主命令注册表
├── dispatch.rs               # 命令分发器
├── cli_flags.rs              # CLI 标志
├── output.rs                 # 输出格式化
└── terminal.rs               # 终端处理
```

**预估**: ~1500 行, **0.5 天**

---

#### **A2: TUI 启动与认证 (P0)**

```
src/cli/
├── tui_launch.rs             # TUI 启动入口 ⭐
│   └── tests.rs
├── login/                    # 登录流程
│   ├── scriptable.rs
│   └── tests.rs
├── startup.rs                # 启动配置
└── provider_init/            # Provider 初始化
    ├── external_auth.rs
    └── tests.rs
```

**预估**: ~1200 行, **0.5 天**

---

#### **A3: 高频命令 (P1)**

```
src/cli/
├── p1_commands.rs            # Phase 1 命令
├── enhanced.rs               # 增强命令
├── slash_commands.rs         # 斜杠命令
├── session_resume.rs         # 会话恢复
├── code_nav.rs               # 代码导航
├── hot_exec.rs               # 热执行
├── pipe_handler.rs           # 管道处理
└── print_mode.rs             # 打印模式
```

**预估**: ~2500 行, **0.5 天**

---

#### **A4: 专业特性 (P2 - 可选)**

```
src/cli/
├── p2_commands.rs            # Phase 2 命令
├── debug.rs                  # 调试命令
├── dap.rs                    # DAP (Debug Adapter Protocol)
├── git_commands.rs           # Git 命令集成
├── config_cmd.rs             # 配置管理
├── review_cmd.rs             # 代码审查
├── build_cmd.rs              # 构建命令
├── completion_gen.rs         # 补全生成
├── cost_tracker.rs           # 成本追踪
├── task_manager.rs           # 任务管理
├── management_commands.rs    # 管理命令
├── expanded_cmds.rs          # 扩展命令
├── claude_compat.rs          # Claude 兼容层
└── selfdev.rs               # 自我开发工具
    └── tests.rs
```

**预估**: ~4000 行, **1 天**

---

#### **A5: 测试文件 (不搬迁!)**

```
src/cli/
├── dispatch_tests.rs         ❌ 留在 src/
├── commands_tests.rs         ❌ 留在 src/
├── provider_init_tests.rs    ❌ 留在 src/
├── auth_test/                ❌ 留在 src/
│   ├── types.rs
│   ├── run.rs
│   ├── probes.rs
│   └── choice.rs
└── args/tests.rs             ❌ 留在 src/
```

**策略**: 测试文件随被测模块一起搬迁，或保留在原位通过 re-export 引用

---

### **Part B: src/tui/ (~200 文件)** 🔴 **巨大!**

#### **B1: 核心 App 结构 (P0 - 必须搬迁)** ⭐⭐⭐

```
src/tui/
├── mod.rs                    # 入口 (100+ 模块声明)
├── app.rs                    # App 主结构体 (上帝模块!)
│   # 包含 80+ 子模块:
│   ├── mod 声明 (第 52-80 行):
│   │   auth, catchup, commands, conversation_state,
│   │   copy_selection, debug, dictation, event_wrappers,
│   │   handterm_native_scroll, helpers, inline_interactive,
│   │   input, input_help, local, misc_ui, model_context,
│   │   navigation, observe, remote, remote_notifications,
│   │   replay, run_shell, runtime_memory, split_view,
│   │   state_ui, turn_memory, turn, todos_view, ...
│   │
│   └── 关键类型:
│       pub struct App { ... }
│       pub enum AppRuntimeMode { RemoteClient, Replay, TestHarness }
│
├── core.rs                   # TUI 核心渲染逻辑
├── backend.rs                # 后端抽象 (crossterm/ratatui)
├── color_support.rs          # 颜色支持检测
└── keybind.rs                # 键盘绑定定义
```

**预估**: **8000+ 行**, **2-3 天** (最复杂部分!)

---

#### **B2: UI 组件系统 (P0)**

```
src/tui/
├── ui_blocks.rs              # UI 块定义
├── ui_blocks_integration.rs  # 块集成
├── ui_actions.rs             # 操作注册表
├── ui_actions_integration.rs # 操作系统集成
├── ui_context_actions.rs     # 上下文操作
├── ui_messages.rs            # 消息显示
├── ui_messages_cache.rs      # 消息缓存
├── ui_streaming.rs           # 流式渲染
├── render_integration.rs     # 渲染集成
├── ui.rs                     # 主 UI 循环
├── ui_diff.rs                # Diff 视图
├── ui_json.rs                # JSON 显示
├── ui_timeline.rs            # 时间线视图
├── ui_input.rs               # 输入处理
├── ui_inline.rs              # 内联交互
├── ui_inline_interactive.rs  # 内联交互组件
├── ui_layout.rs              # 布局管理
├── ui_viewport.rs            # 视口管理
├── ui_tools.rs               # 工具函数
├── ui_theme.rs               # 主题系统
├── ui_status.rs              # 状态栏
├── ui_overlays.rs            # 覆盖层
├── ui_pinned.rs              # 固定面板
│   ├── utils.rs
│   ├── selection.rs
│   ├── layout.rs
│   └── mermaid_debug.rs
├── ui_prepare.rs             # 预处理
├── ui_transitions.rs         # 过渡动画
├── ui_animations.rs          # 动画系统
├── ui_frame_metrics.rs       # 帧率指标
├── ui_display_width.rs       # 宽度计算
├── ui_copy_selection.rs      # 复制选择
├── ui_file_diff.rs           # 文件 Diff
├── ui_changelog.rs           # 变更日志
├── ui_box.rs                 # 盒子布局
├── ui_diagram_pane.rs        # 图表面板
├── ui_url.rs                 # URL 处理
├── ui_debug_capture.rs       # 调试捕获
└── usage_overlay.rs          # 使用提示覆盖
```

**预估**: **12000+ 行**, **1.5-2 天**

---

#### **B3: 信息 Widgets (P1)**

```
src/tui/
├── info_widget.rs            # 信息 Widget 主入口
├── info_widget_text.rs       # 文本信息
├── info_widget_tips.rs       # 提示信息
├── info_widget_todos.rs      # 待办事项
├── info_widget_usage.rs      # 使用情况
├── info_widget_model.rs      # 模型信息
├── info_widget_memory_rs     # 内存渲染
├── info_widget_memory_utils.rs # 内存工具
├── info_widget_graph.rs      # 图表显示
├── info_widget_git.rs        # Git 信息
├── info_widget_overview.rs   # 概览
├── info_widget_layout.rs     # 布局
├── info_widget_swarm_background.rs # Swarm 背景
└── info_widget_tests.rs      # ❌ 测试
```

**预估**: ~3000 行, **0.5 天**

---

#### **B4: 特殊面板 (P1)**

```
src/tui/
├── session_picker/           # 会话选择器 ⭐
│   ├── rs (主入口)
│   ├── filter.rs
│   ├── memory.rs
│   ├── render.rs
│   ├── loading.rs
│   ├── navigation.rs
│   └── tests.rs
│
├── account_picker.rs         # 账户选择器
├── account_picker_render.rs  # 账户选择器渲染
├── login_picker.rs           # 登录选择器
├── markdown.rs               # Markdown 渲染器
├── mermaid.rs                # Mermaid 图表
├── screenshot.rs             # 截图功能
├── remote_diff.rs            # 远程 Diff
├── memory_profile.rs         # 内存画像
├── permissions.rs            # 权限检查
├── layout_utils.rs           # 布局工具
├── stream_buffer.rs          # 流缓冲区
├── test_harness.rs           # 测试框架
├── workspace_client.rs       # 工作区客户端
├── collab_cursors.rs         # 协作光标
└── generated_image.rs        # 生成的图像
```

**预估**: ~4000 行, **0.5-1 天**

---

#### **B5: App 子模块 (P0, 与 app.rs 一起)**

```
src/tui/app/                  # App 的 80+ 子模块!
├── tui_lifecycle.rs          # TUI 生命周期
├── tui_lifecycle_runtime.rs  # 运行时生命周期
├── state_ui.rs               # 状态 UI
├── state_ui_runtime.rs       # 运行时状态 UI
├── state_ui_messages.rs      # 消息状态 UI
├── state_ui_storage.rs       # 存储状态 UI
├── state_ui_maintenance.rs   # 维护状态 UI
├── state_ui_input_helpers.rs# 输入帮助状态 UI
├── commands.rs               # 命令处理
├── commands_review.rs        # 命令审查
├── commands_improve.rs       # 命令改进
├── commands_overnight.rs     # 过夜命令
├── auth.rs                   # 认证 UI
├── auth_types.rs             # 认证类型
├── auth_account_picker.rs    # 账户选择
├── auth_account_picker_saved_accounts.rs
├── auth_account_commands.rs  # 认证命令
├── auth_tests.rs             # ❌ 认证测试
├── input.rs                  # 输入处理
├── input_help.rs             # 输入帮助
├── inline_interactive.rs     # 内联交互
│   ├── preview.rs
│   ├── preview_request.rs
│   ├── openers.rs
│   └── helpers.rs
├── navigation.rs             # 导航
├── observe.rs                # 观察
├── local.rs                  # 本地模式
├── remote.rs                 # 远程模式 ⭐
│   ├── server_events.rs
│   ├── workspace.rs
│   ├── server_event_handlers.rs
│   ├── session_persistence.rs
│   ├── queue_recovery.rs
│   ├── input_dispatch.rs
│   ├── key_handling.rs
│   ├── reconnect.rs
│   ├── tests.rs
│   └── swarm_plan_core.rs
├── remote_notifications.rs   # 远程通知
├── replay.rs                 # 回放模式
├── run_shell.rs              # Shell 运行
├── runtime_memory.rs         # 运行时内存
├── split_view.rs             # 分屏视图
├── copy_selection.rs         # 复制选择
├── dictation.rs              # 听写
├── catchup.rs                # 追赶模式
├── model_context.rs          # 模型上下文
├── misc_ui.rs                # 杂项 UI
├── helpers.rs                # 帮助函数
├── helpers_tests.rs          # ❌ 帮助测试
├── event_wrappers.rs         # 事件包装
├── debug.rs                  # 调试
├── debug_profile.rs          # 调试性能
├── debug_cmds.rs             # 调试命令
├── debug_script.rs           # 调试脚本
├── debug_bench.rs            # 调试基准
├── handterm_native_scroll.rs # 原生滚动
├── turn.rs                   # 回合
├── turn_memory.rs            # 回合内存
├── todos_view.rs             # 待办视图
└── tests/                    # ❌ 大量测试!
    ├── support_failover/
    ├── state_model_poke_*/
    ├── scroll_copy_*/
    ├── remote_startup_input_*/
    ├── remote_events_reload_*/
    └── commands_accounts_*/
```

**预估**: **15000+ 行**, **2-3 天** (最大块!)

---

## 🎯 **现实可行的策略 (3 阶段)**

### **为什么不能一次搬完?**

1. **260+ 文件** = 即使每分钟搬 1 个文件, 也需要 **4+ 小时纯 git mv**
2. **Import 路径修复** = 可能需要 **2-3 天** (TUI 内部依赖极其复杂)
3. **编译验证** = 每次 cargo check 需要 **5-10 分钟**
4. **风险控制** = 一次性搬 260 文件, 出问题很难回滚

### **推荐: 分 3 个 Sub-Batch**

#### **Sub-Batch 7a: CLI 核心 (Day 1)** ✅ **立即开始!**

```
目标: 让 carpai-cli 可启动基本命令

搬迁范围:
✅ src/cli/mod.rs + 15 个核心文件:
   - args.rs, commands.rs, dispatch.rs
   - cli_flags.rs, output.rs, terminal.rs
   - tui_launch.rs, startup.rs
   - login/, provider_init/

预估时间: 0.5-1 天
产出物:
□ cargo check -p carpai-cli 通过
□ carpai --help 可运行
□ carpai chat 可启动 (即使 TUI 是 stub)
```

---

#### **Sub-Batch 7b: TUI 核心 (Day 2-4)** 🔴 **最大挑战**

```
目标: TUI 可显示基本界面

搬迁范围:
✅ src/tui/mod.rs + 核心骨架:
   - app.rs (仅主结构体, 不含全部 80 子模块)
   - core.rs, backend.rs, keybind.rs
   - color_support.rs, layout_utils.rs
   - ui.rs, ui_blocks.rs, ui_actions.rs
   - render_integration.rs

⚠️ 策略: 先搬"骨架", 再逐步填充子模块

预估时间: 2-3 天
产出物:
□ TUI 可启动 (显示空白界面或简单消息)
□ 基本键盘绑定工作
□ 远程/本地模式切换可用
```

---

#### **Sub-Batch 7c: TUI 完整功能 (Day 5-7)** 

```
目标: TUI 功能完整 (可选, 可延后)

搬迁范围:
✅ 所有剩余的 UI 组件:
   - info_widget/* (12 文件)
   - session_picker/* (7 文件)
   - app/* 子模块 (80+ 文件中的关键部分)
   - 特殊面板 (markdown, mermaid, ...)

❌ 可暂缓:
   - 大量测试文件 (app/tests/, ui_tests/)
   - 调试工具 (debug_*.rs)
   - 高级功能 (replay, dictation, ...)

预估时间: 2-3 天
产出物:
□ 完整 TUI 体验 (接近当前 src/tui/)
□ 所有 Widget 正常工作
□ 性能可接受 (> 30 FPS)
```

---

## ⏱️ **详细时间线 (7 天版本)**

### **Day 1: Sub-Batch 7a (CLI 核心)**

```
09:00 - 09:15  创建 Pre-Batch7 Snapshot
09:15 - 10:00  分析 cli/ 依赖关系
10:00 - 11:30  搬迁核心命令模块 (args/commands/dispatch)
11:30 - 12:30  搬迁 TUI 启动模块 (tui_launch/terminal)
12:30 - 13:30  午休
13:30 - 15:00  搬迁认证模块 (login/provider_init)
15:00 - 16:30  Import 路径修复
16:30 - 17:00  编译验证 (cargo check -p carpai-cli)
17:00 - 17:30  创建 Post-Batch7a Tag
```

**🎯 Day 1 目标**: `carpai-cli` 可编译, `carpai --help` 可用

---

### **Day 2-3: Sub-Batch 7b (TUI 骨架)**

```
Day 2 上午:
├─ 分析 app.rs 的 80+ 子模块依赖关系
├─ 识别"最小可运行集" (约 20 个关键子模块)
└─ 开始搬迁 tui/mod.rs + core 模块

Day 2 下午:
├─ 搬迁 app.rs (主结构体)
├─ 搬迁 ui.rs, ui_blocks.rs, ui_actions.rs
├─ 初步编译验证 (会有大量错误)

Day 3 全天:
├─ 修复 import 路径 (最耗时!)
├─ 补充缺失的子模块 (按需)
├─ 实现 agent_bridge.rs (连接 carpai-core)
└─ TUI 可启动并显示简单界面
```

**🎯 Day 3 目标**: `carpai chat` 可启动 TUI (即使是空壳)

---

### **Day 4-5: Sub-Batch 7b 续 (TUI 功能)**

```
Day 4:
├─ 搬迁会话/账户选择器 (session_picker/account_picker)
├─ 搬迁渲染系统 (render_integration/markdown/mermaid)
├─ 实现基本的聊天界面
└─ 键盘事件处理

Day 5:
├─ 搬迁远程模式支持 (remote/)
├─ 搬迁信息 widgets (info_widget/*)
├─ 性能优化 (帧率 > 30 FPS)
└─ Post-Batch7b Tag
```

**🎯 Day 5 目标**: TUI 可用于基本对话

---

### **Day 6-7: Sub-Batch 7c (可选 - 完整功能)**

```
Day 6:
├─ 搬迁高级 UI 组件 (动画/过渡/覆盖层)
├─ 搬迁调试工具 (debug_*.rs)
├─ 搬迁特殊功能 (dictation/replay/split_view)
└─ 全量测试

Day 7:
├─ 清理未使用代码
├─ 性能基准测试
├─ 文档更新
└─ Post-Batch7c Tag (最终)
```

**🎯 Day 7 目标**: 功能完整的 TUI (可选!)

---

## 🔧 **关键技术决策**

### **Q1: app.rs 的 80+ 子模块怎么处理?**

**选项 A: 整体搬迁 (推荐初期)**
```bash
# 将 app/ 目录整体搬迁
git mv src/tui/app crates/carpai-cli/src/tui/app
# 但先只启用 20 个关键子模块, 其余 #[cfg(not)]
```

**选项 B: 拆分为多个模块**
```bash
# 将 app.rs 拆分为:
tui/app/core.rs      # 状态机
tui/app/input.rs     # 输入处理
tui/app/render.rs    # 渲染逻辑
tui/app/remote.rs    # 远程模式
# ... (工作量巨大, 不推荐初期做)
```

**建议**: **先选 A**, 等 TUI 稳定后再考虑 B

---

### **Q2: 测试文件怎么办?**

**策略: 分离测试到独立 crate 或保留在 src/**

```rust
// 方案 1: 保留在 src/ (推荐)
// src/lib.rs 中 re-export:
#[cfg(test)]
pub use carpai_cli::tui::app::tests::*;

// 方案 2: 移到 carpai-cli-tests crate (如果以后有)
```

**建议**: **方案 1**, 测试文件暂时留在 `src/tui/`, 通过 feature gate 控制

---

### **Q3: 如何连接 carpai-core?**

```rust
// crates/carpai-cli/src/agent_bridge.rs

use std::sync::Arc;
use carpai_core::{InferenceBackend, ToolExecutor, SessionStore};

/// TUI ↔ Core Bridge
pub struct AgentBridge {
    core: Arc<CoreContext>,  // 来自 carpai-core
}

impl AgentBridge {
    pub fn new() -> Self {
        // 加载配置
        let config = CoreConfig::load().expect("Failed to load config");
        
        // 构建 Core Context (调用 Group A 提供的函数)
        let core = carpai_core::build_local_agent_context(&config)
            .expect("Failed to build agent context");
        
        Self { core: Arc::new(core) }
    }
    
    /// 发送消息给 Agent
    pub async fn send_message(&self, msg: &str) -> Result<String> {
        // 调用 carpai-core 的 execute_agent_turn
        let response = carpai_core::execute_agent_turn(
            &self.core,
            msg,
        ).await?;
        
        Ok(response.content)
    }
}
```

---

## 🚨 **风险与缓解**

### **风险 1: TUI 内部循环依赖**

**症状**: `error[E0724]: recursive item requires crate visibility`

**缓解**:
```rust
// 使用 pub(crate) 限制可见性
pub(crate) mod internal_state;

// 或提取共享类型到独立模块
pub mod shared_types {
    pub struct AppState { ... }
}
```

### **风险 2: 编译时间爆炸**

**现象**: `cargo check -p carpai-cli` 需要 10+ 分钟

**缓解**:
```toml
# Cargo.toml 中添加:
[profile.dev]
opt-level = 0          # 不优化, 加快编译
debug = false          # 减少调试信息
split-debuginfo = 'off' # Windows 加速

# 使用 cargo-check 的缓存
env CARGO_TARGET_DIR='target/cli-cache'
```

### **风险 3: 工作量超预期 (260 文件太多)**

**Plan B**: 如果 Day 3 结束时 7b 只完成 50%:

1. **冻结当前进度** → Post-Batch7b Tag (部分完成)
2. **优先保证 CLI 可用** → Sub-Batch 7a 必须完整
3. **TUI 采用渐进式** → 先用简版 TUI, 后续迭代
4. **申请延期** → 向项目经理说明实际情况

---

## 📝 **立即行动 (现在!)**

### **Step 1: 创建 Pre-Batch7 Snapshot (5 分钟)**

```bash
./scripts/pre_batch_snapshot.sh batch7
```

### **Step 2: 快速统计 (10 分钟)**

```bash
# 统计实际文件数和代码量
echo "=== CLI Files ==="
find src/cli/ -name "*.rs" ! -name "*tests*" | wc -l

echo "=== TUI Files ==="
find src/tui/ -name "*.rs" ! -name "*tests*" | wc -l

echo "=== Total Lines ==="
find src/cli/ src/tui/ -name "*.rs" ! -name "*tests*" -exec cat {} + | wc -l
```

### **Step 3: 开始 Sub-Batch 7a (立即!)**

按照上面的 Day 1 时间线开始搬迁 CLI 核心模块!

---

## 🎯 **成功标准 (分阶段)**

### **Phase 1 完成 (Day 1):**
- [ ] `cargo check -p carpai-cli`: **0 error**
- [ ] `carpai --help`: 显示帮助信息
- [ ] `carpai version`: 显示版本号
- [ ] Pre/Post Tag 已创建

### **Phase 2 完成 (Day 3-5):**
- [ ] `carpai chat`: 启动 TUI (即使是空壳)
- [ ] TUI 可响应键盘输入 (ESC 退出)
- [ ] 基本的消息发送/接收 (通过 Mock)

### **Phase 3 完成 (Day 7, 可选):**
- [ ] 完整 TUI 体验 (接近当前功能)
- [ ] 所有主要 Widget 工作正常
- [ ] 性能可接受 (> 30 FPS)

---

## 💡 **最后建议**

### **对 CLI/TUI 团队的 3 个忠告:**

1. **🎯 不要试图一天搬完 260 个文件**
   - 分成 Sub-Batch 7a → 7b → 7c
   - 每个 Sub-Batch 都要有独立的 Tag 和验收标准

2. **🔧 先让 CLI 可用, TUI 可以是 Stub**
   - 用户可以先 用 `carpai chat --no-tui` (纯命令行模式)
   - TUI 后续迭代完善

3. **📊 每天汇报实际进度 vs 计划**
   - 如果发现严重低估, **立即升级风险**
   - 申请额外资源或调整 scope

---

> **下一步**: 要不要我现在就帮你:
> 
> - **A) 创建 Pre-Batch7 Snapshot?**
> - **B) 运行文件统计脚本?**
> - **C) 还是直接开始 Sub-Batch 7a 的第一个 git mv?**
