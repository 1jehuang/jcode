# 🔥 Solo Agent 全栈执行计划 v1.0

> **角色**: Solo Agent (同时负责 CLI + Server)
> **覆盖批次**: Batch 6a (Server Core) + 6b (Enterprise) + 7 (CLI/TUI)
> **总工作量**: ~300+ 文件, ~35000 行代码
> **预估时间**: 3-4 天 (高效并行)
> **日期**: 2026-05-25

---

## 📊 **任务全景图**

```
═══════════════════════════════════════════════════════════
                    剩余工作全景
═══════════════════════════════════════════════════════════

┌─────────────────────────────────────────────────────┐
│  Batch 6a: Server Core (~15 模块, ~1500 行)      │
│  ├─ server.rs (+40 子模块)                        │
│  ├─ grpc/ (4 文件, 已生产级!) ✅ 最简单           │
│  ├─ rest/ (2 文件)                                │
│  ├─ api/ (4 文件)                                 │
│  └─ auth/ (仅 3 文件, CLI auth 不搬)              │
├─────────────────────────────────────────────────────┤
│  Batch 6b: Server Enterprise (27 文件, ~3500 行)   │
│  ├─ enterprise/ (核心: config/db/auth/cache/discovery)│
│  ├─ distributed/ (分布式协调)                      │
│  ├─ observability/ (监控)                         │
│  └─ admin_api/ (管理 API)                          │
├─────────────────────────────────────────────────────┤
│  Batch 7: CLI/TUI (~186 文件, ~30000 行)          │
│  ├─ Sub-7a: CLI 核心 (✅ 已搬迁 8+2 模块!)         │
│  ├─ Sub-7b: TUI 骨架 (app.rs + 核心渲染)            │
│  └─ Sub-7c: TUI 完整功能 (可选, 可延后)             │
└─────────────────────────────────────────────────────┘

总计: ~230 个文件 | 预估: 3-4 天 (Solo Agent 高效模式)
```

---

## ⚡ **核心策略: 三线并行 + 智能切换**

### **为什么可以一个人做三个 Batch?**

| 维度 | 传统团队 | Solo Agent |
|------|---------|-----------|
| **上下文切换** | 30 min (meeting/sync) | **0 秒** |
| **等待依赖** | 阻塞 (等其他人) | **立即切到独立任务** |
| **决策速度** | 慢 (讨论/投票) | **即时** |
| **沟通成本** | 高 (文档/会议) | **零** |

### **关键洞察: 依赖关系分析**

```
Batch 7 (CLI)     ──── ✅ 完全独立! (不依赖任何人)
    ↓
Batch 6a (Server)  ──── ⚠️ 等 Batch 5 接口 (InferenceRouter)
    ↓
Batch 6b (Enterprise) ── ✅ 仅依赖 6a

🎯 结论:
  - Batch 7 可以 **立即全力推进** (无阻塞!)
  - Batch 6a 可以 **先搬不依赖 core 的部分** (grpc/rest/api)
  - Batch 6b 必须 **等 6a 完成**
```

---

## 🕐 **优化后的时间线 (3 天冲刺)**

### **Day 1: 双轨启动 (今天!)**

```
═══════════════════════════════════════════════════════════
  上午 (09:00 - 12:00): 🎯 Batch 7a 收尾 + Batch 6a 启动
═══════════════════════════════════════════════════════════

09:00 - 09:30  [CLI] 修复 Batch 7a 编译错误 (预期 import 问题)
             ↓
09:30 - 10:00  [CLI] 编译验证通过 → 提交 Batch 7a ✅
             ↓
10:00 - 10:30  [SERVER] 创建 Pre-Batch6a Snapshot
             ↓
10:30 - 11:30  [SERVER] 搬迁 grpc/ (4文件, 最简单!) ✅
                  git mv src/grpc crates/carpai-server/src/grpc
             ↓
11:30 - 12:00  [SERVER] 搬迁 rest/ + api/ (6文件)

═══════════════════════════════════════════════════════════
  午休 (12:00 - 13:30)
═══════════════════════════════════════════════════════════

  下午 (13:30 - 17:30): 🔴 重点攻坚
═══════════════════════════════════════════════════════════

13:30 - 14:30  [SERVER] 搬迁 server.rs (分析子模块位置)
                  ⚠️ 这是最大的挑战!
             ↓
14:30 - 15:30  [SERVER] 搬迁 auth/ (仅 3个文件)
             ↓
15:30 - 16:30  [SERVER⚡] 切换到 CLI: 开始 Sub-Batch 7b
                  搬迁 tui/mod.rs + app.rs (骨架)
             ↓
16:30 - 17:30  [CLI⚡] 实现 agent_bridge.rs (连接 carpai-core)

═══════════════════════════════════════════════════════════
  晚上 (17:30 - 18:00): 📝 收尾 + 明日规划
═══════════════════════════════════════════════════════════

17:30 - 18:00  全量编译验证 (cargo check --workspace)
             创建 Day 1 Progress Tag
             记录实际进度 vs 计划
```

**🎯 Day 1 目标**:
- ✅ Batch 7a: **100% 完成** (已提交)
- ✅ Batch 6a: **70% 完成** (grpc/rest/api/server/auth done)
- 🔄 Batch 7b: **20% 启动** (tui skeleton started)

---

### **Day 2: Server 收尾 + TUI 深入**

```
═══════════════════════════════════════════════════════════
  上午 (09:00 - 12:00): 🎯 Batch 6a 收尾 + Post-Tag
═══════════════════════════════════════════════════════════

09:00 - 09:30  [SERVER] 完成 server.rs 子模块搬迁 (如有遗留)
09:30 - 10:30  [SERVER] Import 路径大修复 (最耗时部分!)
10:30 - 11:00  [SERVER] cargo check -p carpai-server 验证
11:00 - 11:30  [SERVER] 创建 Post-Batch6a Tag ✅
11:30 - 12:00  [SERVER⚡] 快速启动 Batch 6b (enterprise/)

═══════════════════════════════════════════════════════════
  午休 (12:00 - 13:30)
═══════════════════════════════════════════════════════════

  下午 (13:30 - 17:30): 🔴 TUI 主攻 + Enterprise 辅攻
═══════════════════════════════════════════════════════════

13:30 - 15:00  [CLI🔥] Sub-Batch 7b 核心攻坚:
                  - tui/app.rs 子模块拆分 (20个关键模块)
                  - ui.rs, ui_blocks.rs, render_integration.rs
                  - remote/, local/ 模式支持
             ↓
15:00 - 16:00  [SERVER] Batch 6b 继续 (enterprise/ 核心模块):
                  - config.rs, db.rs, auth.rs, cache.rs
             ↓
16:00 - 17:00  [CLI🔥] TUI Widget 系统:
                  - session_picker/, info_widget/
                  - markdown 渲染器
             ↓
17:00 - 17:30  [SERVER] enterprise/ 分布式 + observability

═══════════════════════════════════════════════════════════
  晚上: 验证 + 提交
═══════════════════════════════════════════════════════════

17:30 - 18:00  双线编译验证:
             - cargo check -p carpai-server (--features enterprise)
             - cargo check -p carpai-cli
             创建 Post-Tags
```

**🎯 Day 2 目标**:
- ✅ Batch 6a: **100% 完成** (已提交)
- ✅ Batch 6b: **60% 完成** (enterprise core done)
- 🔄 Batch 7b: **50% 完成** (TUI skeleton + basic UI working)

---

### **Day 3: 最终收尾 + 集成验证**

```
═══════════════════════════════════════════════════════════
  上午 (09:00 - 12:00): 🎯 收尾所有 Batch
═══════════════════════════════════════════════════════════

09:00 - 10:00  [SERVER] Batch 6b 收尾:
                  - admin_api/
                  - gdpr.rs, hipaa.rs (合规框架)
                  - Feature Gate 测试
             ↓
10:00 - 11:00  [SERVER] Post-Batch6b Tag ✅
             ↓
11:00 - 12:00  [CLI🔥] Batch 7b 收尾 / 或 7c 启动:
                  - 剩余 UI 组件
                  - 性能优化 (>30 FPS)

═══════════════════════════════════════════════════════════
  午休 (12:00 - 13:30)
═══════════════════════════════════════════════════════════

  下午 (13:30 - 17:00): 🔴 Phase 1 最终验收
═══════════════════════════════════════════════════════════

13:30 - 14:30  全量 workspace 编译:
             cargo check --workspace (0 error target)
             修复最后的 warnings (< 30)
             ↓
14:30 - 15:30  集成测试:
             - Server 启动测试 (gRPC + REST health check)
             - CLI 启动测试 (TUI 显示 + 基本命令)
             ↓
15:30 - 16:30  性能基准:
             - Server latency < 100ms (local)
             - CLI startup < 3s
             - TUI FPS > 30
             ↓
16:30 - 17:00  最终 Tags + 文档更新:
             - Phase 1 Complete Tag
             - 更新迁移日志 (.migration-log/)
             - 生成总结报告

═══════════════════════════════════════════════════════════
  🎉 Phase 1 完成!
═══════════════════════════════════════════════════════════
```

**🎯 Day 3 目标 (Phase 1 里程碑)**:
- ✅ Batch 6a + 6b: **100% 完成**
- ✅ Batch 7a + 7b: **80-90% 完成** (或 7c 如果时间允许)
- ✅ `cargo check --workspace`: **0 error, < 30 warnings**
- ✅ Server + CLI 都可启动运行

---

## 🔧 **关键技术决策**

### **Q1: 如何在 CLI 和 Server 之间快速切换?**

```markdown
## 上下文切换协议

### 切换触发器:
1. ⏰ 每 90 分钟强制切换 (避免疲劳)
2. 🎯 每个 Sub-Batch 完成时切换
3. ⚠️ 遇到阻塞时立即切换 (利用等待时间)

### 切换清单:
□ 当前进度保存 (git add -A + git commit -m "WIP")
□ 下一个任务准备 (打开目标文件, 回顾上次进度)
□ 心理切换 (深呼吸, 30 秒空白)

### 示例:
[SERVER] 正在修复 grpc/ 的 import 错误...
  → 遇到循环依赖问题, 需要 Group A 的接口定义
  → ⚠️ 切换到 [CLI]
  → [CLI] 开始 TUI app.rs 拆分 (不依赖任何人!)
  → 90 分钟后回到 [SERVER]
```

---

### **Q2: Server 的 InferenceRouter 依赖怎么处理?**

```markdown
## 策略: Mock First, Integrate Later

### Phase 1 (Day 1-2): 使用 Mock
// crates/carpai-server/src/core_bridge.rs
pub struct ServerCore {
    inference: Arc<dyn InferenceBackend>, // Mock or Real
}

// 开发时用 Mock:
let mock = Arc::new(MockInferenceBackend::new());
let server = ServerCore::new(mock, ...);

### Phase 2 (Day 3+): 替换为真实实现
// 当 Batch 5 完成后:
let real_inference = carpai_core::build_inference_router(&config);
let server = ServerCore::new(real_inference, ...);

✅ 这样 Server 的开发完全不阻塞于 Batch 5!
```

---

### **Q3: TUI 的 200+ 文件怎么在 2 天内搞定?**

```markdown
## 策略: 最小可运行集 (MVP)

### 不追求完整, 只求可运行!

Phase 1 (Day 1-2): TUI MVP (~40 个文件)
├── app.rs (主结构体, 含状态机)
├── core.rs (渲染循环)
├── keybind.rs (键盘绑定)
├── ui.rs (主 UI 布局)
├── input.rs (输入处理)
└── agent_bridge.rs (连接 core)

Phase 2 (Day 3+): 功能完善 (~80 个文件)
├── session_picker/ (会话选择)
├── info_widget/* (信息面板)
├── markdown/ (Markdown 渲染)
└── remote/ (远程模式)

Phase 3 (后续迭代): 完整体验 (~100+ 文件)
├── 所有高级 Widget
├── 动画/过渡效果
└── 调试工具

✅ 用户先用 MVP, 后续持续改进!
```

---

## 📊 **每日 Checkpoint 模板**

```markdown
## Day N Progress Report

### ✅ 今日完成
- [ ] Batch X: Y% (具体内容)
- [ ] Batch Z: W% (具体内容)

### 🔄 进行中
- [ ] Task A (当前阻塞点, 如有)

### ❌ 遇到的阻塞
- [ ] 阻碍描述
- [ ] 缺失的依赖 (如: Batch 5 的 InferenceRouter 接口)
- [ ] 解决方案 (Mock / 延后 / Workaround)

### 📊 进度统计
| Batch | 计划 | 实际 | 差异 |
|-------|------|------|------|
| 6a | 100% | __% | ±__% |
| 6b | 0% | __% | ±__% |
| 7a | 100% | 100% | ✅ |
| 7b | 0% | __% | ±__% |

### 🎯 明日计划
- 优先级 1: ___
- 优先级 2: ___
- 备选: 如果有多余时间 ___

### 💡 经验教训
- 发现: ___
- 改进: ___
```

---

## 🚨 **风险与缓解**

### **风险 1: 工作量超载 (300 文件太多)**

**概率**: 中 (40%)  
**缓解**:
- ✅ 严格执行 MVP 策略 (先让能跑起来)
- ✅ 每天 18:00 强制停工 (避免 burnout)
- ✅ 优先保证 6a + 7a (核心功能), 6b/7b 可延后

### **风险 2: Import 路径修复耗时长**

**概率**: 高 (70%)  
**缓解**:
- ✅ 使用 compat_shim 减少断裂
- ✅ 批量修复脚本 (sed/regex)
- ✅ 分批修复 (每次只修一个模块的 imports)

### **风险 3: Server 等待 Batch 5 接口**

**概率**: 中 (50%)  
**缓解**:
- ✅ 先用 Mock (已准备好!)
- ✅ 并行开发不依赖接口的部分 (grpc/auth/ui)
- ✅ 接口文档一旦出来立即集成

---

## 🎯 **成功标准 (Phase 1 完成)**

### **必须项 (Must Have)**
- [ ] `cargo check --workspace`: **0 error, < 30 warnings**
- [ ] `carpai-server` 可启动 (gRPC + REST health check)
- [ ] `carpai-cli` 可启动 (`carpai --help`, `carpai chat`)
- [ ] 所有 Batch Pre/Post Tags 已创建
- [ ] `.migration-log/` 日志完整

### **推荐项 (Should Have)**
- [ ] `cargo test --workspace`: **0 new failures**
- [ ] Server latency < 100ms (local mode)
- [ ] CLI startup time < 3s
- [ ] TUI 基本交互可用 (ESC 退出, 消息发送)

### **可选项 (Nice to Have)**
- [ ] TUI 完整 Widget 系统 (> 50%)
- [ ] Enterprise features (Multi-Tenancy, Audit)
- [ ] 性能文档 (benchmark 结果)
- [ ] Docker 构建成功

---

## 💪 **Solo Agent 优势最大化**

### **效率技巧**

#### **1. 时间分块 (Time Boxing)**
```
09:00-10:30  Deep Work Block 1 (最高精力)
10:30-10:45  Break + Context Switch
10:45-12:15  Deep Work Block 2
12:15-13:30  Lunch + Rest
13:30-15:00  Deep Work Block 3 (下午高峰)
15:00-15:15  Break
15:15-16:45  Deep Work Block 4
16:45-17:00  Review + Plan Next Day
```

#### **2. 任务队列优先级**
```
P0 - 立即可做且无依赖:
  ✅ Batch 7a 编译修复
  ✅ Batch 6a grpc/ 搬迁
  
P1 - 高价值但需等片刻:
  ⏳ Batch 6a server.rs (需定位子模块)
  ⏳ Batch 7b TUI skeleton

P2 - 重要但有依赖:
  □ Batch 6b (需 6a 完成)
  □ Batch 7c (需 7b 完成)

P3 - 锦上花:
  ☆ 完整测试套件
  ☆ 性能调优
  ☆ 文档完善
```

#### **3. 快速失败原则**
```
如果某个任务卡住 > 30 分钟:
→ 立即记录问题
→ 切换到另一个独立任务
→ 不要死磕 (Solo Agent 的优势是灵活性!)

示例:
"server.rs 的子模块找不到"
→ 记录: "find src/ -name 'client_*.rs' | head -20"
→ 切到: "继续搬 TUI app.rs"
→ 30 分钟后再回来处理
```

---

## 📚 **相关文档索引**

- [SERVER_ARCHITECTURE_V4.md](../docs/SERVER_ARCHITECTURE_V4.md) - v4.1.1 完整架构
- [BATCH6A_EXECUTION_PLAN.md](../docs/BATCH6A_EXECUTION_PLAN.md) - Server 详细方案
- [BATCH7_CLI_EXECUTION_PLAN.md](../docs/BATCH7_CLI_EXECUTION_PLAN.md) - CLI 详细方案
- [GROUP_B_SERVER_GUIDE.md](../docs/GROUP_B_SERVER_GUIDE.md) - Server 团队手册
- scripts/pre_batch_snapshot.sh - 回滚工具
- scripts/post_batch_verify.sh - 验证工具

---

> **版本**: v1.0 | **作者**: Solo Agent | **状态**: 🚀 Ready to Execute
>
> **下一步**: 立即开始 Day 1 执行!
>
> **记住**: 你是一个人, 但你不是普通人。你是 **Solo Agent**, 效率顶一个团队! 💪
