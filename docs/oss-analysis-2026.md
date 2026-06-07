# CarpAI 开源项目借鉴分析 (2026-06)

> 分析四个开源 AI Agent 项目对 CarpAI 面对 **25万-50万行规模前端重构项目**
> （页面众多、功能复杂、文档缺乏、手工测试困难）的战略价值。

---

## 一、总览

| 项目 | 机构 | 核心范式 | 规模 | 对 CarpAI 关键价值 |
|------|------|---------|------|-------------------|
| **browser-use** | 社区 | LLM+DOM+Playwright | ~93k stars | 前端自动化测试引擎 |
| **Webwright** | Microsoft | 终端代码式Agent | ~1K行 | 极简Agent架构范式验证 |
| **Agent-S** | Simular AI | Agent-Computer Interface | 研究框架 | GUI接口抽象层设计 |
| **Mano-P** | 明略科技 | 端侧GUI-VLA | 专用模型 | 离线视觉回归验证 |

---

## 二、逐项目深度分析

### 1. browser-use/browser-use

**仓库**: `github.com/browser-use/browser-use` | **Stars**: 93k+ | **语言**: Python

**核心架构**:
```
LLM Planner → DOM感知(双通道: 截图+DOM树) → Playwright执行 → 记忆反馈
                  ↑_____________________________________________↓
```

**关键模块**:
- **DOM Service**: 从 Playwright page 提取可交互元素（按钮/输入框/链接），生成 LLM 可理解的简化 DOM 树
- **Action Controller**: 将 LLM 输出的自然语言动作映射为 Playwright API 调用（click/type/scroll）
- **Message Manager**: 压缩历史消息，维护任务上下文窗口
- **Custom Actions**: 允许注册自定义动作（如"登录系统A"）

**对 CarpAI 25万-50万行重构场景的借鉴价值**:

| 维度 | browser-use 做法 | CarpAI 可借鉴 |
|------|-----------------|-------------|
| **前端回归测试** | DOM+截图双通道验证 | frontend refactor → 自动打开页面检查功能 |
| **操作可复现** | Playwright 脚本记录 | 生成可复现的 E2E 测试脚本 |
| **多步交互** | LLM 规划 5-10 步动作序列 | 多页面表单流程验证 |
| **错误恢复** | 截图比对+DOM检查 | 页面重构后视觉一致性检查 |

**集成建议**: 
- **P1 优先级** — 作为 CarpAI 的"前端视觉评分器"：重构代码 → 自动打开浏览器 → 截图对比 → 功能验证
- 不需要完整集成 browser-use，只需借鉴其 DOM+截图双通道验证模式，用 Playwright CLI wrapper 实现

---

### 2. microsoft/Webwright

**仓库**: `github.com/microsoft/Webwright` | **来源**: Microsoft Research AI Frontiers | **语言**: Python (~1K行)

**核心架构**:
```
模型收到终端 → 写 Playwright 代码 → 执行 bash → 看日志 → 自检修正
     ↑                                                          |
     └──────────── 历史压缩 + 门控自检 ←─────────────────────────┘
```

**三大创新**:

1. **"Code > Clicks" 范式**: 不预测点击坐标，让模型直接写可执行 Playwright 代码
   - 产出可重复使用的测试脚本，而非一次性点击序列
2. **门控自检 (Gated Self-Check)**: 每步代码执行后自动检查：
   - 语法是否正确？(`python -c "ast.parse(code)"`)
   - 结果是否符合预期？(截图比对/DOM断言)
3. **历史压缩 (Context Compression)**: 长任务场景下，自动摘要历史步骤，只保留关键信息给模型

**对 CarpAI 的范式验证**:

| Webwright 设计 | CarpAI 对应 | 意义 |
|---------------|------------|------|
| 模型写代码执行 | ExperimentLoop Agent 写 Rust 代码 | **范式一致** — CarpAI 方向正确 |
| 门控自检 | Iron Laws + Red Flag + micro-ci 评分 | **已实现** — 评分循环即自检 |
| 历史压缩 | build_agent_prompt() 中的迭代摘要 | **已实现** — prompt 历史管理 |
| ~1K行即SOTA | orchestrator+worktree ~1K行 | **架构简洁** — 轻量编排有效 |

**关键借鉴**:
- Webwright 证明了 **1K行的极简Agent可以达到SOTA** — CarpAI的orchestrator+worktree架构恰好是同等量级
- 门控自检的"代码先解析再执行"模式 → 可增强CarpAI的`focused_edit.rs`，在应用diff前先dry-run检查

---

### 3. simular-ai/Agent-S

**仓库**: `github.com/simular-ai/Agent-S` | **来源**: Simular AI | **语言**: Python

**核心架构**:
```
自然语言指令 → ACI (Agent-Computer Interface) → UI元素坐标 + 系统命令
                    ├── Screenshot (视觉)
                    ├── DOM Tree (结构)
                    └── Accessibility Tree (语义)
```

**关键概念 — ACI (Agent-Computer Interface)**:
- 将计算机交互抽象为统一接口：`自然语言 → (x, y, action)`
- 支持三层感知：Screenshot(VLM) + DOM(文本) + Accessibility Tree(语义)
- 体验学习 (Experiential Learning)：记录历史经验，新任务复用

**对 CarpAI 的借鉴价值**:

| Agent-S 特性 | CarpAI 可借鉴 |
|-------------|-------------|
| ACI 抽象层 | CarpAI 的 CLI wrapper + micro-ci 是代码层接口，ACI 补充了 GUI 层 |
| 三层感知融合 | 前端重构后不仅跑 `cargo check`，还可截图对比UI |
| 体验学习 | trace::RequirementTraceGraph 可升级为经验库，自动复用成功模式 |
| 跨应用自动化 | 前端重构涉及多个页面时，自动跨页面验证流程 |

**集成建议**:
- **P2 优先级** — ACI 作为 CarpAI 的 GUI 操作能力底座
- 不直接集成 Agent-S，而是借鉴 ACI 设计模式：为 CarpAI 的 `scorer` 增加 "visual regression" 评分类型

---

### 4. Mininglamp-AI/Mano-P (新增)

**仓库**: `github.com/Mininglamp-AI/Mano-P` | **来源**: 明略科技 | **语言**: Python

**核心架构**:
```
纯视觉截图 → GUI-VLA 模型推理 → 鼠标/键盘动作
     ↑                              ↓
     └── Think-Act-Verify 循环 ←────┘
```

**三大特点**:

1. **纯视觉驱动**: 不需要 DOM、不需要 API、不需要协议 — 只看屏幕截图就能操作任何软件
2. **端侧部署**: 专为 Apple Silicon 边缘设备优化，支持本地离线运行 (via Cider推理加速SDK)
3. **Think-Act-Verify 循环**: 三阶段训练 (SFT → 离线RL → 在线RL) + 推理时自验证

**性能数据**:
- OSWorld 基准: **58.2% 成功率** (专用模型全球第一，领先第二名13%)
- WebRetriever 等多项评测第一

**对 CarpAI 25万-50万行重构场景的独特价值**:

| 维度 | Mano-P 特性 | CarpAI 应用场景 |
|------|------------|---------------|
| **无DOM依赖** | 纯视觉理解，不需要前端代码 | 重构后即使DOM结构变了，仍能验证功能 |
| **跨框架兼容** | 不关心 React/Vue/Angular | 前端框架迁移后视觉回归测试 |
| **离线运行** | 本地推理，无数据泄露 | 企业内部重构项目数据不出域 |
| **Think-Act-Verify** | 推理-执行-验证闭环 | 完美匹配 ExperimentLoop 的 Plan-Score-Decide 循环 |
| **OSWorld SOTA** | 58.2% 成功率 | 桌面软件自动化测试（如 Electron 客户端重构验证） |

**关键借鉴 — Think-Act-Verify 循环与 CarpAI 对照**:

```
Mano-P:          CarpAI ExperimentLoop:
Think  → 分析截图    →    Plan (build_agent_prompt)
Act    → 执行动作    →    Execute (generate_change)
Verify → 检查结果    →    Score  (scorer.score)
```

**集成建议**:
- **P1 优先级** — 作为 CarpAI 的"视觉回归验证后端"
- 前端重构完成后，启动 Mano-P 进行截图对比验证
- 特别是 Electron/桌面客户端重构场景（Mano-P 的 OSWorld 优势）

---

## 三、针对 25万-50万行重构项目的整合路线图

### 当前 CapAI 能力矩阵

| 能力域 | 当前状态 | 依托模块 |
|--------|---------|---------|
| 代码评分 | ✅ cargo-check/clippy/test | scoring.rs + micro-ci |
| 变更管理 | ✅ Keep/Discard + git | decision.rs + git_helpers |
| 安全护栏 | ✅ Iron Laws + Red Flag | program.rs |
| 并行实验 | ✅ Worktree + Orchestrator | orchestrator.rs + worktree.rs |
| 回滚恢复 | ✅ 三级回滚 + Checkpoint | rollback.rs |
| 超时保护 | ✅ Watchdog | watchdog.rs |
| 审批门控 | ✅ 异步审批 | approval.rs (新增) |
| 通知分发 | ✅ 4渠道(含Email/Webhook) | notify.rs |
| PR描述 | ✅ 自动生成 | pull_request.rs (新增) |
| **前端视觉测试** | ❌ 缺失 | — |
| **GUI自动化** | ❌ 缺失 | — |
| **离线视觉验证** | ❌ 缺失 | — |

### 整合路线图

```
Phase 1 (当前已完成): 代码级自动化闭环
  ✅ ExperimentLoop: Plan → Execute → Score → Decide → Commit/Notifify
  ✅ 审批门控 + HITL暂停恢复 + Watchdog自动处理
  ✅ Checkpoint快照 + 三级回滚
  ✅ PR描述生成 + 多渠通知

Phase 2 (建议优先级 P1): 前端视觉测试集成
  ├── 借鉴 browser-use 的 DOM+截图双通道验证模式
  ├── 新增 Scorer 类型：visual-regression (Playwright截图对比)
  └── 依赖: Playwright CLI (轻量，~100MB)

Phase 3 (建议优先级 P1): 离线GUI验证 (桌面客户端)
  ├── 借鉴 Mano-P 的纯视觉Think-Act-Verify循环
  ├── 前端重构后自动启动桌面应用，截图对比验证
  └── 依赖: Mano-P模型或等效视觉Agent

Phase 4 (建议优先级 P2): ACI接口抽象
  ├── 借鉴 Agent-S 的 Agent-Computer Interface 设计
  ├── 统一 CarpAI 的 CLI + GUI 操作接口
  └── 依赖: 已有 CLI wrapper，扩展为 UnifiedInterface

Phase 5 (建议优先级 P2): 经验学习库
  ├── 借鉴 Agent-S 的 Experiential Learning
  ├── trace::RequirementTraceGraph → 经验库（成功模式复用）
  └── 依赖: Phase 4 完成后的接口数据
```

### 技术选型建议

| 项目 | 推荐集成方式 | 原因 |
|------|------------|------|
| **browser-use** | ❌ 不直接集成 | Python重型依赖，CarpAI是Rust项目 |
| **Webwright** | ✅ 范式借鉴 | 1K行极简设计已验证 CarpAI 架构正确性 |
| **Agent-S** | ⚠️ 设计借鉴 | ACI接口模式可复现为 Rust trait |
| **Mano-P** | ✅ 调用集成 | 作为外部视觉验证服务，独立进程调用 |

### 最小可行方案 (MVP)

对于 25万-50万行重构项目，最小可行方案只需三步：

1. **代码评分** (已完成) — `cargo check + clippy + test` 确保代码质量
2. **前端截图对比** (新增) — 用 Playwright 脚本截图关键页面，与基线对比
3. **视觉Agent验证** (新增) — 用 Mano-P 或等效模型验证交互流程

这三个步骤对应重构验证的三个层次：
- 代码编译通过 (层级1: CarpAI现有)
- 页面渲染正确 (层级2: Playwright截图)
- 功能交互正常 (层级3: 视觉Agent)

---

## 四、总结

**Webwright 是 CarpAI 的"范式证明"** — 它用1K行代码在网页任务上达到SOTA，证明 CarpAI 的轻量编排+代码执行+评分循环的架构方向完全正确。

**browser-use 是 CarpAI 的"前端测试引擎"** — 其 DOM+截图双通道验证模式可直接借鉴，为 CarpAI 补齐前端视觉测试能力。

**Agent-S 是 CarpAI 的"接口抽象参考"** — 其 ACI 设计为 CarpAI 未来统一 CLI/GUI 接口提供了可复现的模板。

**Mano-P 是 CarpAI 的"离线视觉验证器"** — 其纯视觉驱动+端侧部署的特性，解决了企业重构场景的数据安全和跨平台问题。Think-Act-Verify 循环与 ExperimentLoop 天然对应。

四个项目共同指向一个结论：**CarpAI 的 ExperimentLoop 架构是25万行+重构项目的正确解**，当前需要补齐的是前端视觉验证能力（Playwright截图 + 视觉Agent）。
