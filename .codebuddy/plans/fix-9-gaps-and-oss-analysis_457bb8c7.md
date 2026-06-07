---
name: fix-9-gaps-and-oss-analysis
overview: 补齐 Plan/Telemetry/Delivery 断裂带的9个余留缺口，串联成端到端闭环；并分析 browser-use/Webwright/Agent-S 三个开源项目对 CarpAI 面对25万-50万行规模重构项目的战略价值。
todos:
  - id: create-approval-module
    content: 新建 approval.rs — 异步审批门控(ApprovalGate + ApprovalMode)，提供 request_approval 方法，支持 Interactive/Headless/Timeout 三种模式
    status: completed
  - id: integrate-approval-watchdog-checkpoint
    content: 修改 lib.rs — 在 run() 中集成：每次迭代前调用 checkpoint()、用 watchdog.guard_agent/guard_score 包裹操作、审批门控插入 Red Flag 检查后
    status: completed
    dependencies:
      - create-approval-module
  - id: implement-hitl-pause-resume
    content: 实现 HITL pause/resume — ExperimentLoop 增加 pause(String)/resume() 方法，run() 循环中加入 Paused 状态检测
    status: completed
    dependencies:
      - integrate-approval-watchdog-checkpoint
  - id: implement-email-webhook-real
    content: 修改 notify.rs — 实现 Email(SMTP)真实发送(lettre)和 Webhook HTTP POST(reqwest)
    status: completed
  - id: create-pr-description-generator
    content: 新建 pull_request.rs — 基于 trace::RequirementTraceGraph 生成 PR 描述(Markdown格式)
    status: completed
  - id: activate-notify-and-loopconfig
    content: 修改 lib.rs + LoopConfig — 激活通知联动：添加 enable_approval/enable_hitl/notify 字段，run()完成时调用 send_plan_complete
    status: completed
    dependencies:
      - implement-email-webhook-real
      - create-approval-module
  - id: create-oss-analysis-doc
    content: 创建 docs/oss-analysis-2026.md — 深度分析 browser-use/Webwright/Agent-S 三个项目的架构、核心机制及对CarpAI的借鉴价值，给出针对25-50万行重构项目的整合建议
    status: completed
  - id: final-verify
    content: 最终验证 — cargo check --lib 零错误 + cargo test --lib 全部通过 + git commit
    status: completed
    dependencies:
      - integrate-approval-watchdog-checkpoint
      - implement-hitl-pause-resume
      - implement-email-webhook-real
      - create-pr-description-generator
      - activate-notify-and-loopconfig
---

## 任务1: 修复三条断裂带，补齐剩余缺口

将 `Plan(需求分析) → 过程执行 → 结果分发(Email)` 串联为端到端闭环，修复9个高危缺口中尚未完成的6个。

### P1→P2 断裂带 (需求→执行)

**新建异步审批门控模块** (`approval.rs`)：当前 ExperimentLoop 中无任何审批机制。需要新增 `ApprovalGate` 类型，提供 `request_approval()` 异步等待人类批准的方法。审批门控插入在 Plan 完成、Agent 生成代码之前——只有人类批准后，Agent 才被允许执行代码变更。

**串联追溯链**：当前 `trace.rs` 已集成 `record_iteration()` 到 `run()` 中，但追溯链与审批/通知尚无关联。需要将 `TraceEntry` 中的 `requirement_id` 和 `approval_status` 字段打通，使每行追溯都能定位到"哪个需求→是否通过审批→产生了什么变更→通知了谁"。

### P2→P3 断裂带 (执行→分发)

**实现 HITL pause/resume**：LoopState 已定义 `Paused{reason}` 变体，但 `ExperimentLoop` 缺少 `pause()` 和 `resume()` 方法。需要在 `LoopConfig` 中加入 `enable_hitl` 开关，在迭代循环中加入 `await_for_approval()` 步骤，使人类可暂停实验进行干预。

**激活 Watchdog 和 Checkpoint**：`watchdog.rs`(235行)和 `rollback.rs`(147行)的 `checkpoint()` 尚未在 `run()` 中调用。需要在每次迭代开始前调用 `rollback.checkpoint()` 创建快照，在 Agent 生成和评分阶段用 `watchdog.guard_agent()` 和 `watchdog.guard_score()` 包裹异步操作，超时自动降级/终止。

### P3 断裂带 (分发落地)

**实现 Email(SMTP) 和 Webhook**：`notify.rs` 中 `send_email_notification()` 和 `send_webhook_notification()` 当前为 mock(只记日志返回true)。需要集成 `lettre` crate 实现真实 SMTP 发送，集成 `reqwest` 实现真实 HTTP POST。

**新建 PR 描述生成器** (`pull_request.rs`)：基于 `trace.rs` 中的需求追溯链数据，自动生成 Pull Request 描述，包含：变更摘要、修改文件清单、通过的需求/微任务、评分变化、风险提示。

**激活通知联动**：`ExperimentLoop::run()` 中第309-310行 `notify` 调用被 TODO 注释掉。需要在 `LoopConfig` 中加入 `notify: NotifyConfig` 字段，在 `run()` 完成时调用 `self.notifier.send_plan_complete()`，在 overnight 结束后调用 `send_overnight_morning_report()`。

## 任务2: 分析三个开源项目的价值

针对 CarpAI 面对 25万-50万行前端重构项目(页面多、文档缺、测试难)的场景，分析以下三个项目能提供的参考：

| 开源项目 | 核心技术 | 对CarpAI的参考维度 |
| --- | --- | --- |
| **browser-use** | LLM+DOM解析+Playwright执行+记忆反馈 | 前端自动化测试、页面视觉验证、表单填写测试 |
| **Webwright** | 终端代码式Agent(~1K行)、模型写Playwright代码+自检 | 极简Agent架构设计、代码优于点击的范式转换 |
| **Agent-S** | ACI接口、自然语言→UI坐标、多模态体验学习 | GUI自动化接口、人机交互桥接层设计 |


### 核心框架要求

- 最小化 diff，手术刀式修改现有文件
- 每个模块新增不超过 300 行
- `cargo check -p carpai-experiment-loop --lib` 零错误为每个步骤的验证标准
- 模块拆分应独立可编译，避免编译时循环依赖

## 实现方案

### 任务1: 断裂带修复

#### 模块拆分策略

```
crates/carpai-experiment-loop/src/
├── lib.rs             [MODIFY] 集成断裂带修复
├── approval.rs        [NEW] 异步审批门控
├── pull_request.rs    [NEW] PR描述生成器
├── notify.rs          [MODIFY] Email(SMTP)+Webhook真实实现
└── LoopConfig          [MODIFY] 新增 enable_hitl + enable_approval + notify 字段
```

#### 实施步骤

**Step 1: 新建 `approval.rs` — 异步审批门控**

类型设计：

- `ApprovalGate` 提供 `request_approval(context: &str, spec: &ProgramSpec) -> Result<ApprovalResult>` 异步方法
- `ApprovalResult` 枚举：`Approved` / `Rejected{reason}` / `Timeout`
- 审批模式：`Interactive`(等待stdin输入) / `Headless`(自动批准，用于CI) / `Timeout`(超时自动拒绝)
- 不可使用 `format!` 中带 `r"` 或 `#` 前缀的字符串（避让 Rust 2024 词法限制）

**Step 2: 在 ExperimentLoop 中集成审批+Watchdog+Checkpoint**

修改 `lib.rs::ExperimentLoop::run()`：

- 每次迭代开始前调用 `self.rollback.checkpoint()?`
- Agent 生成包裹 `self.watchdog.guard_agent("agent_gen", async { ... }).await`
- 评分包裹 `self.watchdog.guard_score("scoring", async { ... }).await`
- 审批门控插入在 Red Flag 检查后、实际执行评分前：

```
if self.config.enable_approval && change.has_changes() {
match self.approval.request_approval(&change.description, &self.spec).await {
ApprovalResult::Approved => { /* continue */ }
_ => { self.rollback.rollback(RollbackLevel::Soft)?; continue; }
}
}
```

**Step 3: 实现 HITL pause/resume**

在 `ExperimentLoop` 中新增两个方法：

- `pause(reason: String)` → `self.state = LoopState::Paused{reason}`
- `resume()` → `self.state = LoopState::Running`
在 `run()` 中每次迭代开头检查 `Paused` 状态，循环等待直到 `resume()` 被调用。

**Step 4: 实现 Email/Webhook 真实发送**

修改 `notify.rs` 的 `Cargo.toml`，添加 `lettre` 和 `reqwest` 依赖（optional features）。实现：

- `send_email_notification`: 使用 `lettre::Message::builder()` 构建邮件，`lettre::SmtpTransport` 发送
- `send_webhook_notification`: 使用 `reqwest::Client::new().post(url).json(&payload).send()` 发送

**Step 5: 新建 `pull_request.rs` — PR描述生成**

基于 `trace::RequirementTraceGraph` 数据生成 PR 描述（Markdown格式）：

- `generate_pr_description(trace: &RequirementTraceGraph, spec: &ProgramSpec) -> String`
- 模板结构：变更摘要 + 需求覆盖 + 修改文件 + 评分变化 + 风险提示

**Step 6: 激活通知联动**

`LoopConfig` 添加 `notify: NotifyConfig` 字段，`run()` 完成时调用 `self.notifier.send_plan_complete()`。`trace::TraceEntry` 增加 `notified: bool` 字段追踪通知状态。

### 任务2: 开源项目分析

三个项目的深度分析将以 Markdown 文档形式输出至 `docs/oss-analysis-2026.md`，包含：

1. **browser-use** 对 CarpAI 的参考价值：

- DOM解析+截图双通道感知 → CarpAI 可借鉴用于前端代码重构后的视觉回归测试
- Action-Validation 闭环 → 对应 CarpAI 的 micro-ci 评分循环
- 自定义动作注册 → 对应 CarpAI 的 MCP 工具生态

2. **Webwright (~1K行)** 对 CarpAI 的参考价值：

- 终端代码式 Agent ("Code > Clicks") → CarpAI 的核心范式一致：Agent 写代码而非模拟点击
- 门控自检(gated self-check) → 对应 CarpAI 的 Iron Laws + Red Flag
- 历史压缩(context compression) → 对应 CarpAI 的 build_agent_prompt() 中的历史截断
- 极简哲学(~1K行达到SOTA) → CarpAI 的 orchestrator+worktree 架构恰好是一千行级别的编排

3. **Agent-S** 对 CarpAI 的参考价值：

- Agent-Computer Interface (ACI) → CarpAI 的 micro-ci/delivery_pipeline 是代码接口，ACI 补全了 GUI 接口
- 体验学习(experiential learning) → CarpAI 的 ExperimentLoop 中的迭代记录 + trace 追溯链可升级为经验库
- 多模态 UI 理解 → 建议 CarpAI 引入截图对比能力用于前端代码重构后的视觉验证

4. **针对 25-50万行重构项目的整合建议**：

- P0: Webwright 的终端代码式 Agent 模式(已验证 CarpAI 范式正确)
- P1: browser-use 的 DOM+视觉双通道验证(补充前端回归测试)
- P1: Agent-S 的 ACI 接口设计(为 CarpAI 的 GUI 操作能力打底)
- P2: 用 CarpAI 的 ExperimentLoop 驱动 browser-use 实现全自动前端迁移+验证

### 目录结构

```
crates/carpai-experiment-loop/
├── Cargo.toml                    # [MODIFY] 新增 lettre/reqwest optional deps
├── src/
│   ├── lib.rs                    # [MODIFY] 集成审批/看门狗/快照/通知/暂停恢复
│   ├── approval.rs               # [NEW] 异步审批门控(ApprovalGate + ApprovalMode)
│   ├── pull_request.rs           # [NEW] PR描述生成器(generate_pr_description)
│   └── notify.rs                 # [MODIFY] Email(SMTP)真实实现 + Webhook HTTP
docs/
└── oss-analysis-2026.md          # [NEW] 三项目分析 + CarpAI整合建议
```

### 验证矩阵

```
Step 1-2: cargo check -p carpai-experiment-loop --lib → 零错误
Step 3:   cargo check -p carpai-experiment-loop --lib → 零错误
Step 4:   cargo check -p carpai-experiment-loop --lib → 零错误
Step 5:   cargo check -p carpai-experiment-loop --lib → 零错误
Step 6:   cargo check -p carpai-experiment-loop --lib → 零错误
Each step: cargo test --lib → 新增测试全部通过
```