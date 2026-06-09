# CarpAI 组织智能 — 多项目并发协作架构

> 对标: Kimi K2.6 300 Agent 组织智能
> CarpAI: 200 学生 / 5-20 项目 / 系统调度

---

## 架构对比

```
Kimi K2.6 "组织智能":
  300 Agent → 一个宏大目标 (研究员+编辑+项目经理)
  核心竞争力: 多角色协同 + 宪法式规则

CarpAI "组织智能":
  200 学生 → 5-20 项目并发 × 10-40 人/项目
  核心竞争力: 多项目调度 + AI 辅助的 Scrum 管理
```

## 并发模型

```
CarpAI Server (1 台)
  │
  ├── 项目 A (智慧城市后台, 30 人, Rust + TS)
  │   ├── carpai-desk × 30 (每人一个 Agent)
  │   ├── Gitea + SonarQube (CI/CD + 质量门禁)
  │   └── Plane (Sprint 管理)
  │
  ├── 项目 B (AI 引擎, 20 人, Python + C++)
  │   ├── carpai-desk × 20
  │   ├── Gitea + SonarQube
  │   └── Plane
  │
  ├── 项目 C (数据平台, 15 人, Go + React)
  │   ├── carpai-desk × 15
  │   └── ...
  │
  └── ... (最多 20 个项目并发)
```

## Kimi vs CarpAI

| 维度 | Kimi K2.6 | CarpAI |
|------|-----------|--------|
| Agent 数量 | 300 (模型内角色) | 200 (真实学生) |
| 项目数量 | 1 (一个宏大目标) | 5-20 (大学多项目) |
| 协作方式 | 模型内 Agent 协作 | 人+AI 混合协作 |
| 治理框架 | 宪法式规则 (模型内) | CONSTITUTION.md + CONVENTIONS.md |
| 调度系统 | 模型自身调度 | ExperimentLoop + delivery_pipeline |
| 质量保障 | 研究员+编辑互审 | SonarQube + OCR + 13 坏味道 |

## 关键差异

```
Kimi:  "组织智能" 在模型内部
       ↓
       模型 → 分配 300 个角色 → 自我协调 → 出成果

CarpAI: "组织智能" 在系统架构
       ↓
       系统 → 分配给 200 名学生 → Agent 辅助 → 人审核 → 出成果

人不必像 Kimi Agent 一样工作
人只需要: 理解需求 → 参与评审 → 验收发布
其余由 CarpAI Agent 搞定
```

## 多项目调度核心

```
CarpAI MultiClientCache (3 层 KV):
  所有项目共享前缀缓存 → 98%+ 命中率

CarpAI 多租户:
  项目 A 看不到项目 B 的数据 (RBAC 19 种权限)

CarpAI v2.0 Plane:
  每项目独立 Sprint 看板 → AI 分配任务 → 跟踪进度
```
