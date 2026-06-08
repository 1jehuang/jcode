# CarpAI 路线图

> 人的重心: 理解需求 → 参与阶段评审 → 验收发布
> CarpAI 的目标: 其余全链路自动化

---

## v1.0 — 分布式算力 AI 开发软件 (当前)

**对标**: Cursor · Claude Code · Codex

**定位**: AI 编程能力不输竞品，分布式算力 + 企业功能超越

| 模块 | 能力 | 对标竞品 |
|------|------|:--:|
| AI 编程 | 188 工具 + 14 性能模式 + 5 AST 重构 + LSP rename | 同级 |
| 代码质量 | 13 种坏味道 + SOLID + 死代码检测 + 复杂度分析 | 超越 |
| 系统重构 | ExperimentLoop 闭环 + 原子事务 + 四层回滚 | 独有 |
| Token 优化 | 5 引擎 85% 节省 | 独有 |
| 可观测性 | 14 维度指标 + OTLP + Jaeger | 超越 |
| KV Cache | 三层架构 98%+ 命中率 | 超越 |
| 多租户 | RBAC 19 种权限 + GDPR + HIPAA | 独有 |
| 桌面端 | carpai-desk (Lapce 消化) | 对标 Cursor |
| CLI | carpai-cli 60+ 子命令 | 对标 Claude Code |

**v1.0 不包含**: Gitea/SonarQube/MeterSphere/Plane/Bugzilla 集成 (留到 v2.0)

---

## v2.0 — AI 驱动的企业级自动化项目开发系统 (预告)

**定位**: 超越 AI 编程助手，成为企业级自动化项目管理中枢

**核心理念**:
```
v1.0: 人 + AI 协作写代码               (对标竞品)
v2.0: 人只负责 需求→评审→验收, AI 搞定其余   (超越竞品)
```

### v2.0 新增

| 模块 | 能力 | 自动化内容 |
|------|------|-----------|
| Gitea 集成 | MCP → PR 自动创建/审查/修复 | 替代人工 Code Review |
| SonarQube 集成 | MCP → 质量门禁自动响应 | 阻塞 Bug 自动修复 |
| MeterSphere 集成 | MCP → 自动化回归测试 | 测试→Bug→修复闭环 |
| Plane 集成 | MCP → 任务智能分配 | Sprint 规划辅助 |
| Bugzilla 集成 | MCP → 缺陷生命周期 | 自动指派+追踪 |
| Kvrocks/Tair | 200 并发共享缓存 | 学生团队免 Redis |

### v2.0 人机分工

```
人的工作 (不可替代):
  ├── 需求分析 (Domain Knowledge)
  ├── 阶段评审 (Architecture Decision)
  └── 验收发布 (Quality Sign-off)

CarpAI 的工作 (自动化):
  ├── 代码生成 (188 工具)
  ├── 质量检查 (SonarQube → AI Fix)
  ├── 测试执行 (MeterSphere → Bugzilla)
  ├── 任务分配 (Plane → Developer)
  ├── CI/CD (Gitea Actions)
  └── 缓存加速 (KV Cache 98%+)
```

### 预计时间线

```
v1.0: ✅ 当前 (2026-06-08)
v1.1:   192 工具生产级稳定性验证
v1.2:   carpai-desk 首版发布
v2.0:   5 工具深度集成 (目标: 2026 Q3-Q4)
```

---

## 设计原则

| 原则 | 说明 |
|------|------|
| 人的重心不可自动化 | 需求理解、架构评审、验收发布 |
| v1.0 对标竞品 | 在 AI 编程维度不输 |
| v2.0 超越竞品 | 在项目管理维度建立壁垒 |
| MCP 是桥梁 | 所有外部工具通过 MCP 标准化接入 |
| 分布式优先 | 200 人并发是企业级底线 |
