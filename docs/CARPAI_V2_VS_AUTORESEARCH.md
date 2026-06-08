# CarpAI v2.0 vs Karpathy AutoResearch — 对比

> AutoResearch: 630行 Python, ML 训练实验, 23K stars
> CarpAI ExperimentLoop: Rust crate, 20+ 模块, 通用代码生成

---

## 核心理念相同

```
AutoResearch:  Agent → 改代码 → 运行 → 看结果 → 决定 → 循环
CarpAI Loop:   Agent → 改代码 → 评分 → 决策 → Git → 循环

两者都是: 自主实验 → 自动评估 → 迭代优化
```

## 区别

| 维度 | AutoResearch | CarpAI ExperimentLoop | CarpAI v2.0 |
|------|:--:|:--:|:--:|
| **语言** | 630行 Python | Rust crate, 20+模块 | — |
| **领域** | ML 训练实验 | 通用代码重构 | 通用 + 项目管理 |
| **评分器** | loss/accuracy | cargo check + clippy + test + 前端视觉 | 同左 + SonarQube |
| **回滚** | git reset | checkpoint + undo + git + deploy | 四层回滚 |
| **审批** | 无 | 3种审批模式 | +人工决策点 |
| **TDD** | 无 | TDD Agent (FullCycle) | 同左 |
| **安全** | 无 | Watchdog + ACI 门控 | 同左 |
| **通知** | 无 | Email + Webhook + Plan联动 | +Slack |
| **MR 生成** | 无 | 自动 PR 描述 | 同左 |

## 关键差异

```
AutoResearch = 极简版 ExperimentLoop (ML 专用)
CarpAI Loop  = 工程化 + 通用化 + 企业级版

AutoResearch: "让 AI 自己跑 ML 实验"
CarpAI Loop:  "让 AI 自己改代码、编译、测试、提交、部署"
              + v2.0: "让 AI 还管需求→审查→缺陷→发布"

二者的关系:
  Karpathy 提出理念 (630行)
  CarpAI 工程实现 (20+ 模块 Rust)
  v2.0 扩展到项目管理
```

## CarpAI 的 ExperimentLoop 直接引用

```rust
// crates/carpai-experiment-loop/src/lib.rs line 3:
//! 自主实验循环引擎 — 结合 AutoResearch 协议和 CLI-Anything 理念。
```

> **CarpAI 不是 v2.0 才做这事 — v1.0 就已有完整的 ExperimentLoop (20+ 模块 Rust crate)。Karpathy 提出了天才的极简理念，CarpAI 将其工程化为企业级产品。**
