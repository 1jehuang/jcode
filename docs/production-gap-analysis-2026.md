# CarpAI 生产就绪度 + OSS 借鉴 + 孤立模块审计报告

> 日期: 2026-06-07 | 状态: 完整评估

---

## 一、四大开源项目借鉴分析

### 1. D4Vinci/Scrapling — 自适应网页抓取框架 (56k Stars)

**核心能力**:
| 能力 | 技术实现 | 对 CarpAI 价值 |
|------|---------|---------------|
| 自适应解析器 | 网站改版自动重定位元素（自愈） | P0: 重构项目的前端逆向分析时，Scrapling 可自动抓取页面结构进行前后对比 |
| 反反爬虫 | 绕过 Cloudflare/WAF（TLS指纹、headless检测） | P1: 企业客户内部系统常有WAF保护，需要反反爬才能做前端自动化测试 |
| MCP Server | 内置 MCP 协议，AI Agent 可直接调用 | **可直接集成**: CarpAI 的 MCP Client 已有桥梁，只需配置 |
| 性能 | 比 BeautifulSoup 快 700x，比 MechanicalSoup 快 767x | P1: 大项目（500+ 页面）的全面抓取需要高性能 |
| 并发爬取 | Scrapy 风格的 Spider API | P2: 并行检查多个前端页面 |

**CarpAI 应借鉴的技术点**:
- **自愈选择器**: `Scrapling.find("button.login", auto_heal=True)` 模式 → 可移植到 `frontend_scorer.rs`，当页面结构变化时自动重定位关键元素
- **MCP 直连**: 通过 MCP 调用 Scrapling 做页面 DOM 提取 → 替代当前的 curl 模式
- **反反爬链**: 企业版需要绕过内部 SSO 门户的 WAF

### 2. velobase/velobase-harness — AI SaaS 商业化模板 (355 Stars)

**核心能力**:
| 能力 | 技术实现 | 对 CarpAI 价值 |
|------|---------|---------------|
| Stripe 计费 | 用量计费 + 订阅管理 | P0: CarpAI 企业版完全缺失计费模块 |
| 用户归因 | Affiliate 追踪 + 转化分析 | P1: 开源社区的推荐传播机制 |
| 用量限额 | 按组织/用户/API Key 的配额 | P1: 与现有 `enterprise/quota.rs` 互补 |
| Launchpad | 自动生成 AI Agent 的 IDE prompt | P2: IDE 集成提示词模板 |
| T3 Stack | Next.js 16 + tRPC + Prisma | P2: 前端技术栈参考 |

**CarpAI 的短板对比**:

| 维度 | CarpAI 现状 | velobase-harness | 差距 |
|------|-----------|-----------------|:--:|
| 计费系统 | ❌ 无 | ✅ Stripe + 用量计费 | 🔴 |
| 用户管理 | ⚠️ 基础 RBAC | ✅ 组织+团队+角色 | 🟡 |
| API Key 管理 | ⚠️ 有但 TODO 未完成 | ✅ 完整 CRUD | 🟡 |
| 用量仪表盘 | ⚠️ 有统计无可视化 | ✅ Dashboard UI | 🟡 |

### 3. mattpocock/skills — Agent Skills 实战集 (74k Stars)

**21+ 个 Skills 清单**:
| Skill | 功能 | CarpAI 对应 |
|-------|------|------------|
| `/grill-me` | 需求对齐（反问澄清） | ⚠️ 部分: SocraticPrompter |
| `/tdd` | 红-绿-重构循环 | ⚠️ 部分: tdd_agent.rs (孤立!) |
| `/diagnose` | Bug 深度诊断 | ❌ 无 |
| `/prd` | 自动生成 PRD + Issues | ❌ pull_request.rs (仅 Markdown) |
| `/improve-codebase-architecture` | 架构改进建议 | ❌ 无 |
| `/code-review` | 代码审查（按模式） | ⚠️ 部分: enterprise/review.rs |
| `/fix-bug` | Bug 修复工作流 | ❌ 无 |
| `/refactor` | 安全重构 | ⚠️ 部分: ExperimentLoop |
| `/write-tests` | 测试生成 | ❌ 无 |
| `/document` | 文档生成 | ❌ 无 |

**CarpAI 的 Skill 系统现状**:
- `skill_gen.rs` — Skill 模板生成器 ✅
- `skill_trigger.rs` — Socratic 对话 + Skill 注入 ✅
- 但缺乏 **21 个实战 Skill 模板** — 这块完全是空白

**Skill 格式**（mattpocock 模式）:
```yaml
name: grill-me
description: Reverse-interview the user to clarify requirements
triggers: ["/grill-me", "clarify requirements"]
steps:
  - Ask about constraints
  - Confirm scope
  - Identify non-goals
output: Clear spec doc
```

### 4. study8677/awesome-architecture — 架构决策知识库

**26 张架构图覆盖**:
| 领域 | 覆盖内容 | CarpAI 参考价值 |
|------|---------|---------------|
| AI 网关 | 多模型路由/限流/降级 | `unified-scheduler` 架构验证 |
| RAG | 检索增强生成架构 | `carpai-rag` (孤立!) 架构参考 |
| Agent | 多 Agent 协作模式 | Swarm 架构参考 |
| 推理服务 | 模型推理服务架构 | `distributed-inference` 参考 |
| 向量数据库 | Milvus/PGVector 选型 | `milvus_adapter` 验证 |

---

## 二、CarpAI vs 竞品生产就绪度评估

### 2.1 竞品对标矩阵

| 维度 | Claude Code | Cursor | Codex | CarpAI 现状 | 差距 |
|------|:--:|:--:|:--:|:--:|:--:|
| **IDE 集成** | ✅ VSCode/JetBrains | ✅ 自有IDE | ✅ VSCode | ⚠️ `ide-integration` 孤立 | 🔴 |
| **多模型支持** | ✅ Claude | ✅ GPT/Claude | ✅ GPT | ✅ 5+ providers | ✅ |
| **代码补全** | ✅ 实时 | ✅ 实时 | ✅ 实时 | ⚠️ `completion` crate 完整 | 🟡 |
| **Agent 循环** | ✅ 多步推理 | ✅ Agent | ✅ 多步 | ⚠️ Experiment Loop | 🟡 |
| **企业功能** | ✅ Teams/SSO | ✅ Business | ✅ Enterprise | ⚠️ 部分实现 | 🔴 |
| **计费系统** | ✅ API计费 | ✅ 订阅 | ✅ 订阅 | ❌ 无 | 🔴 |
| **MCP 协议** | ✅ 完整 | ❌ | ✅ 部分 | ✅ MCP Client/Server | ✅ |
| **Skills 系统** | ✅ 丰富 | ❌ | ✅ | ⚠️ 基础 | 🟡 |
| **浏览器自动化** | ✅ Playwright | ❌ | ❌ | ⚠️ Bridge+MCP | 🟡 |
| **性能监控** | ✅ 内置 | ✅ | ✅ | ⚠️ Prometheus | 🟡 |
| **合规认证** | ✅ SOC2 | ✅ SOC2 | ✅ SOC2 | ⚠️ GDPR/HIPAA代码完整 | 🟡 |
| **社区生态** | 🔥 最大 | 🔥 | 🔥 | 🥶 小众 | 🔴 |

### 2.2 carpai-server 逐模块生产就绪度

| 模块 | 文件数 | 状态 | 阻塞项 |
|------|:--:|:--:|------|
| **REST API** | 3 | 🟢 就绪 | — |
| **gRPC 服务** | 7 | 🟡 60% | session/tool/health 服务返回 `unimplemented` |
| **WebSocket** | 1 | 🟢 就绪 | 消息回显模式 |
| **JWT 认证** | 1 | 🟢 就绪 | HS256 签名 |
| **API Key** | 1 | 🟡 有TODO | 需从配置/数据库加载有效 key |
| **RBAC** | 1 | 🟢 就绪 | 4角色/8权限 |
| **多租户** | 1 | 🟡 框架完整 | 配额执行待完善 |
| **配额管理** | 1 | 🟡 框架完整 | 硬限制执行逻辑待补 |
| **用量追踪** | 1 | 🟡 统计完整 | 仪表盘可视化缺失 |
| **数据库迁移** | 1 | 🟢 就绪 | SQLite+PG+pgvector |
| **节点发现** | 1 | 🟡 框架完整 | 生产测试不足 |
| **分布式推理** | 1 | 🟡 调度器完整 | 容错/故障转移待验证 |
| **CPU 推理** | 1 | 🟡 可用 | 性能待基准测试 |
| **合规 (GDPR/HIPAA)** | 3 | 🟢 代码完整 | 缺认证审计 |
| **审计日志** | 1 | 🟢 就绪 | — |
| **管理后台** | 4 | 🟢 路由完整 | UI 缺失 |
| **健康检查** | 2 | 🟢 就绪 | liveness/readiness/deep probes |
| **Prometheus** | 1 | 🟢 就绪 | 15+ 指标 |
| **TLS** | 1 | 🟢 就绪 | gRPC TLS 支持 |
| **编译通过** | 全部 | ✅ | `cargo check` 零错误 |

### 2.3 与竞品的关键差距总结

| 差距 | 严重度 | 影响 |
|------|:--:|------|
| **无计费系统** | 🔴 阻断 | 无法商业化 |
| **IDE 集成孤立** | 🔴 阻断 | 竞品核心能力缺失 |
| **Skills 模板缺失** | 🔴 严重 | 用户体验差 |
| **gRPC 服务未完成** | 🟡 中等 | 高并发场景受限于 REST |
| **API Key 管理未完成** | 🟡 中等 | 企业部署阻塞 |
| **用量可视化缺失** | 🟡 中等 | 运营不可见 |
| **社区生态弱** | 🟡 中等 | 长期增长瓶颈 |

---

## 三、孤立/孤儿模块审计

### 3.1 完全孤立的 Workspace Crate（17个）

以下 crate 在 `Cargo.toml` workspace members 中声明，但**不被根 crate 或任何其他 crate 依赖**：

| # | Crate | 路径 | 大小 |
|---|-------|------|------|
| 1 | `carpai-agent-advanced` | `crates/carpai-agent-advanced/` | 10 files |
| 2 | `carpai-context-management` | `crates/carpai-context-management/` | — |
| 3 | `carpai-p2-features` | `crates/carpai-p2-features/` | 12 files |
| 4 | `carpai-session-persist` | `crates/carpai-session-persist/` | 10 files |
| 5 | `carpai-hooks` | `crates/carpai-hooks/` | — |
| 6 | `carpai-sandbox` | `crates/carpai-sandbox/` | 11 files |
| 7 | `carpai-ide-integration` | `crates/carpai-ide-integration/` | — |
| 8 | `carpai-config-dynamic` | `crates/carpai-config-dynamic/` | — |
| 9 | `carpai-defaults` | `crates/carpai-defaults/` | — |
| 10 | `carpai-rag` | `crates/carpai-rag/` | — |
| 11 | `carpai-codebase` | `crates/carpai-codebase/` | — |
| 12 | `carpai-project-builder` | `crates/carpai-project-builder/` | — |
| 13 | `carpai-ci-generator` | `crates/carpai-ci-generator/` | — |
| 14 | `carpai-experiment-loop` | `crates/carpai-experiment-loop/` | 20 files (~200KB) |
| 15 | `carpai-mobile-core` | `crates/carpai-mobile-core/` | — |
| 16 | `carpai-mobile-sim` | `crates/carpai-mobile-sim/` | — |
| 17 | `carpai-desktop` | `crates/carpai-desktop/` | 14 files |

### 3.2 Experiment-Loop 内部孤儿模块（4个）

在 `crates/carpai-experiment-loop/src/lib.rs` 中已声明，但**从未被 ExperimentLoop 或其他模块调用**：

| # | 模块 | 文件 | 行数 | 功能 |
|---|------|------|:--:|------|
| 1 | `aci` | `aci.rs` | 470 | P3: ACI 抽象层 + 门控自检 |
| 2 | `focused_edit` | `focused_edit.rs` | 390 | 精确代码编辑计划 |
| 3 | `pull_request` | `pull_request.rs` | 180 | PR 描述生成器 |
| 4 | `tdd_agent` | `tdd_agent.rs` | 390 | TDD 红绿循环代理 |

### 3.3 core/analysis 孤立模块（2个）

在 `crates/carpai-core/src/analysis/mod.rs` 中声明，但**从未被外部调用**：

| # | 模块 | 文件 | 功能 |
|---|------|------|------|
| 1 | `browser_test` | `browser_test.rs` | 前端路由检测 + HTTP 测试 |
| 2 | `e2e_acceptance` | `e2e_acceptance.rs` | 5层 E2E 功能验收 |

### 3.4 根 crate 孤立模块（1个）

| # | 模块 | 文件 | 功能 |
|---|------|------|------|
| 1 | `browser_bridge` | `src/browser_bridge.rs` | Chrome 浏览器检测 + Native Host |

### 3.5 合计

| 类别 | 数量 | 代码量估计 |
|------|:--:|:--:|
| 孤立 workspace crates | 17 | ~80+ files |
| experiment-loop 内部孤儿 | 4 | ~1,430 行 |
| core/analysis 孤儿 | 2 | ~620 行 |
| 根 crate 孤儿 | 1 | ~346 行 |
| **合计** | **24** | **~2,400+ 行 + 17 crates** |

---

## 四、修复优先级与行动计划

### P0: 阻断性缺陷（必须先修）

| # | 问题 | 修复方案 |
|---|------|---------|
| 1 | **无计费系统** | 新建 `carpai-billing/` crate: Stripe + 用量计费 |
| 2 | **IDE 集成孤立** | 激活 `carpai-ide-integration` → 接入 carpai-server |
| 3 | **API Key 管理 TODO** | 补全 `auth/api_key.rs` 中的数据库加载逻辑 |

### P1: 高价值功能补齐

| # | 问题 | 修复方案 |
|---|------|---------|
| 4 | **Skills 模板缺失** | 参考 mattpocock/skills 创建 21 个 Skill 模板 |
| 5 | **gRPC 服务未完成** | 实现 session/tool/health 服务的 unimplemented 方法 |
| 6 | **实验循环孤立** | 将 `carpai-experiment-loop` crate 接入根 crate (替换 src/experiment_loop.rs) |
| 7 | **browser_bridge 接入** | 在实验循环中集成 browser_bridge 做前端评分 |
| 8 | **前端爬取增强** | 通过 MCP 接入 Scrapling 替代 curl 模式 |

### P2: 内部孤儿模块激活

| # | 孤儿模块 | 激活方案 |
|---|---------|---------|
| 9 | `aci.rs` | 在 ExperimentLoop::run() 中初始化 `AciEngine` |
| 10 | `focused_edit.rs` | Agent 生成变更前调用 `FocusedEditor::plan() ` |
| 11 | `pull_request.rs` | run() 完成后调用 `generate_pr_description()` |
| 12 | `tdd_agent.rs` | IronLaws.enforce_tdd=true 时实例化 `TddAgent` |
| 13 | `browser_test.rs` | 接入 ScoringRule 的 FrontendVisual 分支 |
| 14 | `e2e_acceptance.rs` | 在 QualityGate 阶段运行 |

### P3: 架构参考与长期优化

| # | 问题 | 参考 |
|---|------|------|
| 15 | 架构文档 | awesome-architecture 的 26 张架构图 |
| 16 | 商业模型 | velobase-harness 的计费+归因模式 |
| 17 | 测试覆盖 | 为所有激活的模块补充单元测试 |
| 18 | 竞品追赶 | IDE 深度集成 + Skill 生态建设 |
