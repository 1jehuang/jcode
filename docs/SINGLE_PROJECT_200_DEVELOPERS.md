# CarpAI v2.0 — 单项目 200 人协同开发

> 比多项目更难的场景: 200 人协作一个大型系统
> CarpAI v2.0 5 工具集成 = 为大团队协同而生

---

## 场景

```
智慧城市平台 (SmartCity Platform)

200 学生 → 分 15 个功能模块:
  ├── 用户认证 (8人)     ├── 数据中台 (20人)
  ├── 地图服务 (15人)     ├── 消息推送 (10人)
  ├── 支付系统 (12人)     ├── 设备管理 (18人)
  ├── 实时监控 (15人)     ├── 报表引擎 (12人)
  ├── AI 分析 (20人)      ├── 管理后台 (10人)
  ├── 移动端 (18人)        ├── 开放 API (8人)
  ├── 安全审计 (6人)       ├── CI/CD (4人)
  └── 架构组 (4人, 跨模块审查)
```

## 核心挑战 & CarpAI 方案

### 1. Bug 追踪

```
没有 CarpAI:
  Bug 发现 → 人工判断归属模块 → 指派 → 等待 → 沟通 → 修复

有 CarpAI:
  MeterSphere 自动回归 → 失败用例 → Agent 分析堆栈
  → 定位到模块 → 自动 Bugzilla 创建 → 指派模块负责人
  → Plane 关联 Task → 触发 #bugfix 标签
```

### 2. Bug 修复

```
没有 CarpAI:
  开发者收到 Bug → 分析 → 修代码 → 手动 PR → 等待审查

有 CarpAI:
  Bugzilla → CarpAI Agent 自动修复尝试:
    ├── 简单 Bug (空指针/类型错误) → Agent 自动修 → 发起 PR
    ├── 中等 Bug (逻辑错误) → Agent 生成修复建议 → 开发者确认
    └── 复杂 Bug (架构问题) → Agent 分析根因 → 指派架构组
```

### 3. 代码合并 (200人最难环节)

```
没有 CarpAI:
  15 个模块同时 PR → 合并冲突 → 人工解决 → 多次冲突 → 拖延

有 CarpAI:
  Gitea PR → CarpAI 自动:
    ├── SonarQube 质量门禁 (Blocker 自动拒绝)
    ├── OCR diff 审查 (行级标注, 3秒内出结果)
    ├── 冲突预测 (检测 PR 间潜在冲突, 提前告警)
    └── 自动合并 (Quality Gate PASS + 无冲突 → 自动 merge)
  
  每周合并窗口: AI 编排 15 个模块的合并顺序
```

### 4. 模块间协作

```
架构组 × CarpAI:
  - API 契约变更: 自动检测 → 通知所有依赖模块
  - 数据库迁移: 自动生成 migration → 所有模块同步
  - 跨模块调用: Agent 检查兼容性 → 提前预警

CarpAI Agent = 虚拟项目经理
  - 每个模块: 独立 Sprint
  - 跨模块: AI 协调依赖和集成
  - 200 人: RBAC 19 种权限 + 审计日志
```

## 全链路

```
需求 (Plane Epic)
  → 拆分 User Story (每个 ≤ 3 天)
  → 分配模块负责人
  → 开发 (carpai-desk × 200)
  → 提交 (Gitea PR, 关联 Plane Task #TASK-123)
  → CI/CD (SonarQube + OCR 自动审查)
  → 测试 (MeterSphere 自动回归)
  → Bug (Bugzilla 自动追踪)
  → 修复 (CarpAI Agent 自动修复)
  → 合并 (AI 编排合并顺序)
  → 验收 (人工)
  → 发布
```

## 关键技术

| 技术 | 场景 | 200人并发 |
|------|------|:--:|
| KV Cache 3层 | 所有学生共享代码索引 | 98%+ |
| MultiClientCache | 3客户端共享前缀 | 95%+ |
| SonarQube MCP | PR 质量门禁 | 并行 |
| OCR MCP | diff 动态审查 | 3s/PR |
| MeterSphere MCP | 自动化回归 | 10并发 |
| Bugzilla MCP | 缺陷追踪闭环 | 自动 |
| Plane MCP | 多模块 Sprint | 15看板 |
