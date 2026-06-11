# CarpAI v2.0 — 多项目 300 人协同开发

> 5 个项目、300 名程序员、6 大开源工具深度集成
> CarpAI v2.0 不只是一个 AI 编程助手，而是**自动化编程→调试→提交的项目管理中枢**

---

## 一、场景全景

```
300 程序员 × 5 项目

智慧城市 (SmartCity)        — 200 人  主仓库
智慧交通 (SmartTraffic)     — 25 人   独立仓库
智慧农业 (SmartAgri)        — 25 人   独立仓库
智慧水务 (SmartWater)       — 25 人   独立仓库
智慧环卫 (SmartSanitation)  — 25 人   独立仓库
```

所有 5 个项目共享 CarpAI 基础设施，但独立 Sprint、独立代码仓库、独立质量门禁。

---

## 二、CarpAI v2.0 双核定位

### 2.1 核 A：个体编程能力（对标 Cursor + Claude Code）

| 能力 | Cursor | Claude Code | CarpAI v2.0 |
|------|:------:|:-----------:|:-----------:|
| 上下文感知补全 | ✅ | ✅ | ✅ Multiedit + FIM |
| 跨文件编辑 | ✅ | ✅ | ✅ 三层补全（AST→LLM→Memory） |
| Agent 自主循环 | ❌ | ✅ | ✅ 三段式并发工具执行 |
| 终端 IDE（TUI） | ❌ | ✅ | ✅ ratatui 多面板 |
| MCP 协议 | 有限 | ✅ | ✅ 完整 MCP 客户端/服务端 |
| LSP 集成 | ✅ | ❌ | ✅ Diagnostics + CodeActions |
| **私有化部署** | ❌ | ❌ | ✅ 无需外网**
| **企业级 RBAC** | ❌ | ❌ | ✅ 19 种权限**

> *这是 CarpAI 对标 Cursor/Claude Code 的底线：300 个程序员打开 carpai-desk，能单打独斗高效编程。

### 2.2 核 B：项目管理中枢（CarpAI 独有）

Cursor 和 Claude Code 止步于"帮一个程序员写代码"，CarpAI v2.0 需要做到"帮 300 个程序员协同交付软件"。

这意味着 CarpAI 必须**深度集成下游工具链**，而不只是调用 MCP 工具。

---

## 三、6 大工具集成矩阵

### 3.1 Gitea + Gitea Actions（代码托管与 CI/CD）

| 定位 | 替代 GitLab 的轻量级私有化平台 |
|------|------|
| 优势 | 资源占用极低，内置 Gitea Actions 兼容 GitHub Actions 语法，通过 YAML 编排 Rust/C++/TS 流水线 |
| **CarpAI 集成点** | |

```
Gitea PR 事件 → CarpAI Agent 自动:
  ├── OCR diff 审查（行级标注，3s 内出结果）
  ├── 冲突预测（检测同仓库内 PR 间潜在冲突）
  ├── 跨项目影响分析（项目 A 改了 API → 警告项目 B/C）
  └── 质量门禁 PASS + 无冲突 → 自动 merge

Gitea Actions 触发 → CarpAI:
  ├── 编译失败 → Agent 自动分析 build log → 尝试修复
  ├── 测试失败 → Agent 定位失败用例 → 关联 Bugzilla
  └── 发布成功 → 通知依赖项目的 CarpAI Agent 重建索引
```

### 3.2 SonarQube Community Edition（代码质量守门员）

| 定位 | 多语言代码质量扫描 |
|------|------|
| 支持 | C++、Rust、TypeScript、Python |
| **CarpAI 集成点** | |

```
PR 阶段自动拦截:
  ├── 内存泄漏风险 → CarpAI 提取 SonarQube issue → 自动生成修复建议
  ├── 类型错误 → Agent 定位到具体行 → 自动发起修复 PR
  ├── 安全漏洞 → 阻塞合并 + 通知架构组
  └── 代码坏味道 → 记录到技术债务看板

CarpAI 增强 SonarQube:
  └── 静态规则"一刀切" → Agent 理解上下文，区分"真问题"和"合理偏差"
```

### 3.3 MeterSphere v3（测试管理与执行）

| 定位 | 一站式开源持续测试平台 |
|------|------|
| 能力 | 接口自动化测试、UI 测试、性能压测 |
| **CarpAI 集成点** | |

```
每日自动回归 → 失败用例列表:
  ├── Agent 分析失败堆栈 → 定位代码行
  ├── 判断类型:
  │   ├── 环境问题 → 通知 Ops
  │   ├── 新增 Bug → 自动创建 Bugzilla，指派模块负责人
  │   └── 测试脚本问题 → 建议修改 MeterSphere 用例
  └── 性能基准偏离 → Alert + 关联最近 commit 的 author

前后端联调:
  └── 接口变更 → Agent 自动更新 MeterSphere 测试用例 → 同步回归
```

### 3.4 Plane + Bugzilla（项目管理 + 缺陷追踪）

| 工具 | 定位 |
|------|------|
| Plane | 宏观需求管理、Sprint 规划、可视化看板 |
| Bugzilla | 底层缺陷生命周期追踪 |

```
CarpAI Agent = 虚拟项目经理:

需求 → 开发 → 提交 → 测试 → Bug → 修复 → 验收:
  │       │      │       │       │     │       │
  │       │      │       │       │     │       └── 人工验收 → Plane 更新状态
  │       │      │       │       │     └── Agent 自动修(简单) / 建议(中等) / 分析+指派(复杂)
  │       │      │       │       └── MeterSphere 发现 → Bugzilla 自动创建
  │       │      │       └── Gitea Actions 触发 CI → SonarQube 门禁
  │       │      └── Gitea PR（关联 Plane Task #TASK-123）
  │       └── Agent 辅助编程（carpai-desk × 300）
  └── Plane Epic → 拆分 User Story → 分配模块负责人
```

跨 5 个项目的管理视图：

```
Plane:
  ├── 智慧城市看板     (15 模块 Sprint)
  ├── 智慧交通看板     (独立 Sprint)
  ├── 智慧农业看板     (独立 Sprint)
  ├── 智慧水务看板     (独立 Sprint)
  ├── 智慧环卫看板     (独立 Sprint)
  └── 跨项目总览看板   (依赖关系 + 风险预警)
```

### 3.5 Kvrocks / Tair-Community（缓存中间件）

| 定位 | 国产开源 Redis 平替，规避版权风险 |
|------|------|
| **CarpAI 集成点** | |

```
KV Cache 三层（300 人共享）:
  │
  ├── L1: 本地内存缓存（每台机器独立）
  │   └── 单开发者热代码索引
  │
  ├── L2: Kvrocks 共享缓存（项目级）
  │   └── 同项目所有开发者共享 AST 索引、SonarQube 结果
  │
  └── L3: Kvrocks 全局缓存（跨项目）
      └── 跨项目符号索引、API 契约、合并依赖图

Kvrocks 还承担:
  ├── 分布式锁（Agent 并发合并时的排他控制）
  ├── Session 状态（300 个 carpai-desk 实例的 Agent 状态）
  └── 流式任务队列（编译、测试、审查的异步调度）
```

---

## 四、多项目特有架构能力

### 4.1 跨仓库符号索引

```
Agent 在智慧交通项目中发现函数调用 getRouteData()
  → 搜索 CarpAI 全局索引
  → 发现定义在智慧城市项目的 api/routing.rs
  → Agent 自动补充上下文：参数签名 + 返回类型 + 使用示例
```

### 4.2 跨项目影响分析

```
智慧城市 API 变更（/api/v2/location → /api/v3/location）:
  → CarpAI 扫描所有 5 个仓库
  → 发现 智慧交通 + 智慧环卫 引用了此 API
  → 自动创建影响分析报告 + 为两个项目创建 Plane Task
  → 触发相关 CI 检查
```

### 4.3 Agent 资源调度

```
300 个开发者 → 5 个项目 → 20 个 Agent（CarpAI Server）:

调度策略:
  ├── P0: 架构组 reviewer（跨项目代码审查）
  ├── P1: 合并窗口（并发处理 5 个项目的 PR queue）
  ├── P2: 日常 Agent 辅助（每个开发者 1:1 Agent）
  └── P3: 后台任务（夜间索引重建、全量测试回归）
```

### 4.4 跨项目 CI/CD 级联

```
智慧城市发布 v3.2:
  → 触发智慧交通依赖检查 pipeline
  → 触发智慧环卫依赖检查 pipeline
  → 所有依赖项目 CI PASS → 标记兼容
  → 任一失败 → Agent 分析 + 创建修复 Task
```

---

## 五、全链路流程（端到端）

```
Plane Epic "智慧城市 v3.2 - 实时数据中台"
  │
  ├── 拆分为 8 个 User Story（每个 ≤ 3 天）
  ├── 分配 200 人中的 40 人 + 架构组 2 人 reviewer
  │
  ├── 开发阶段（carpai-desk × 42 人）:
  │   ├── 个人编程（对标 Cursor/Claude Code）
  │   ├── Agent 实时检查跨模块兼容性
  │   └── Agent 检查跨项目 API 影响
  │
  ├── 提交阶段:
  │   ├── Gitea PR + 关联 Plane Task #TASK-xxx
  │   ├── SonarQube 质量门禁（自动拦截 Blocker）
  │   ├── OCR diff 审查（3s 内反馈）
  │   ├── CarpAI 冲突预测（与同仓库其他 PR 是否冲突）
  │   └── 跨项目影响检查
  │
  ├── 合并阶段:
  │   ├── 质量 PASS + 无冲突 → AI 编排合并顺序
  │   ├── 合并窗口: CarpAI 按依赖拓扑排序合并 42 个 PR
  │   └── 合并后触发级联 CI
  │
  ├── 测试阶段:
  │   ├── MeterSphere 自动回归
  │   ├── 失败 → Agent 分析堆栈 → Bugzilla 自动创建
  │   └── 性能基准偏离 → Alert Ops
  │
  └── Bug 修复阶段:
      ├── 简单 Bug → CarpAI Agent 自动修复 → 发起 PR
      ├── 中等 Bug → Agent 生成修复建议 → 开发者确认
      └── 复杂 Bug → Agent 分析根因 → 指派架构组
```

---

## 六、技术架构总览

```
┌─────────────────────────────────────────────────────────────┐
│                    CarpAI v2.0 架构                          │
│                                                              │
│  ┌──────────────────┐    ┌──────────────────┐               │
│  │  carpai-desk ×300 │    │  CarpAI Server   │               │
│  │  (TUI 终端 IDE)   │◄──►│  (Agent 编排引擎) │               │
│  └──────────────────┘    └────────┬─────────┘               │
│                                    │                         │
│           ┌────────────────────────┼────────────────────┐    │
│           │     6 工具深度集成层 (SDK 嵌入 + MCP)         │    │
│           │                                               │    │
│           │  Gitea SDK   CarpAI内置   MeterSphere        │    │
│           │  (REST直连)  规则引擎L1  (TestRunner内置)     │    │
│           │    │            │              │              │    │
│           │    │      →Docker SQ L2   MCP可选连接         │    │
│           │    │            │              │              │    │
│           │  CI/CD ◄── L1+L2质量门禁 ◄── 自动回归         │    │
│           │                                               │    │
│           │  Plane MCP   Bugzilla MCP  Kvrocks SDK       │    │
│           │    │            │              │              │    │
│           │    │      缺陷追踪      RESP协议直连           │    │
│           │  Sprint      Bug闭环      KV Cache 3层         │    │
│           │    │            │        分布式锁+队列          │    │
│           └───────────────────────────────────────────────┘    │
│                                                              │
│  ┌──────────────────────────────────────────────────────┐    │
│  │               共享 AI 能力层                           │    │
│  │                                                        │    │
│  │  LLM Router (Deepseek/OpenAI/Kimi)                     │    │
│  │  KV Cache 三层 (本地→项目→全局)                        │    │
│  │  跨仓库符号索引 + API 契约图                            │    │
│  │  RBAC 19 种权限 + 审计日志                              │    │
│  └──────────────────────────────────────────────────────┘    │
└─────────────────────────────────────────────────────────────┘
```

---

## 七、与 v1.0 的关系

| 维度 | v1.0 (当前) | v2.0 (目标) |
|------|-----------|-----------|
| 定位 | 个人 AI 编程助手 | 300 人团队编程 + 项目管理中枢 |
| 规模 | 单用户 | 多项目 / 多仓库 / 200+ 并发 |
| 对标 | Copilot/Cursor | Cursor + GitLab + Jira 的 AI 融合体 |
| 工具集成 | MCP 协议层 | 6 工具深度集成（双向） |
| 项目感知 | 当前工作区 | 跨 5 项目 / 跨仓库 |
| 缓存 | 本地 | Kvrocks 三层分布式缓存 |
| 权限 | 无 | RBAC 19 种细粒度权限 |

---

## 八、集成方式决策（已定）

> 决策三原则：
> 1. 不能降低 CarpAI 原有的编程能力
> 2. 系统运行要求高效、自动化、无缝衔接
> 3. 尽可能少的硬件资源和一键部署，不要分开部署

### 8.1 决策总表

| 工具 | 集成方式 | 部署 | 核心理由 |
|---|---|---|---|
| **Gitea** | SDK 嵌入 | ✅ 必须部署 | PR diff 动辄几百 KB，MCP 编解码不可接受；PR hook ≤100ms |
| **SonarQube** | **L1 内置引擎 + L2 Docker** | ✅ Docker 一键启动 | 内置引擎做快速门禁 ≤3s，Docker SonarQube 做 6000+ 规则深度扫描 |
| **MeterSphere** | 内置 test runner + MCP 可选 | ⚠️ 按需外部 | 日常回归用内置 runner，UI/性能测试再连 MeterSphere |
| **Plane** | MCP | 外部 web 服务 | Sprint 看板必须独立部署（面向非技术人员）；延迟需求不敏感 |
| **Bugzilla** | MCP | 外部 web 服务 | Bug 生命周期低频操作，MCP 足够；必须保留独立缺陷追踪 |
| **Kvrocks/Tair** | SDK（RESP 直连） | ✅ 必须部署 | 缓存查询 0.2ms vs MCP 的 5ms，300 人高频访问下差距不可接受 |

### 8.2 各工具详细方案

#### Gitea — SDK 嵌入

```
方案: CarpAI 内置 Gitea REST API Client
● PR webhook → CarpAI 自带 HTTP endpoint 直接接收，不走中间层
● 调用 /api/v1/repos/{owner}/{repo}/pulls 等端点
● OCR diff 审查在本地内存完成，不额外请求外部服务
```

#### SonarQube — 分层方案（L1 内置 + L2 Docker）

```
为什么不能只用自建规则引擎:
  自建50~100 条规则 vs SonarQube 6000+ 条（30+ 语言，20 年积累）
  做不到: C++ MISRA 合规、OWASP Top 10 深度检测、技术债务量化
  300 人 + C++/Rust/TS/Python 多语言 → 质量风险不可接受

为什么 Docker SonarQube 不违反"一键部署":
  docker-compose up -d = 一行命令
  硬件增量: +2GB RAM（32GB 服务器足够）

分层方案:
  L1 第一道（内置，必须，≤ 3s）:
    CarpAI 规则引擎
    ├── 阻断级规则: 内存泄漏模式、null deref、unsafe 审计
    ├── 安全基:     硬编码密钥、SQL 注入模式、命令注入
    ├── 代码坏味道:   过长函数、过深嵌套、重复代码块
    └── 目的:        快速拦截明显问题，不阻塞开发流程

  L2 深度扫描（Docker，Merge Request 触发，30s~2min）:
    SonarQube CE（docker-compose 一键启动）
    ├── 完整规则集:        6000+ 条多语言规则
    ├── C++ 深度检测:      MISRA 合规、UB、内存安全
    ├── 安全漏洞:          OWASP Top 10、CWE Top 25
    ├── 技术债务看板:      自动计算修复时间、分级
    └── 目的:             大规模项目的质量底线

两者的关系:
  不是替代，是接力
  L1 PASS → L2 深度扫描 → SonarQube Quality Gate → 合并决策
  L1 失败 → 直接拒绝（不触发 L2，节省 SonarQube 资源）
  L2 失败 → 生成修复建议 → 开发者确认
```

#### MeterSphere — 内置 test runner + MCP 可选

```
方案: CarpAI 内置 test orchestrator（Rust ~500 行）
  输入:  cargo test / pytest / jest 的标准输出
  处理:  解析失败用例 → 定位代码行 → 关联 Bugzilla
  优势:  零额外部署，与 PR 流程无缝衔接

MeterSphere 保留为可选:
  部署条件:  需要 UI 自动化测试 + 性能压测时
  连接方式:  MCP 协议
  硬件成本:  Java + MySQL + 消息队列（按需投入）
```

#### Plane — MCP（只读 + 有限写入）

```
方案: MCP 协议直连 Plane API
  只读:  查询 Sprint 看板、Task 状态、模块分配
  写入:  Agent 可在 Task 评论中附加自动化分析结果
  不写入: 不自动修改 Sprint 排期（保留人为决策权）

延迟:  Plane 查询 200ms 完全可接受（非实时路径）
```

#### Bugzilla — MCP

```
方案: MCP 协议直连 Bugzilla API
  ● bugzilla.search(query)    — 查询 Bug
  ● bugzilla.create(summary)  — MeterSphere 失败 → 自动创建
  ● bugzilla.update(id)       — Agent 修复 → 自动更新状态

非实时操作，MCP 性能足够。
```

#### Kvrocks/Tair — SDK（RESP 协议直连）

```
关键数据:
  缓存查询走 MCP:  JSON-RPC 编码 + HTTP RT + 解码 ≈ 5ms/次
  缓存查询走 SDK:  Redis RESP 协议直连 ≈ 0.2ms/次
  300 人 × 每秒数十次缓存查询 → MCP 方案不可接受

方案: CarpAI 内嵌 redis-rs crate，RESP 协议直连 Kvrocks/Tair
  ● L1 本地内存 (独立)       — 单开发者热代码
  ● L2 Kvrocks 项目级         — 同项目所有开发者共享 AST 索引
  ● L3 Kvrocks 全局           — 跨项目符号索引 + API 契约图
  ● 分布式锁                  — Agent 并发合并的排他控制
  ● Session 状态              — 300 个 carpai-desk 实例

Kvrocks 作为基础设施独立部署一次即可。
```

### 8.3 最终部署拓扑

```
            ┌──────────────────────────────────────────────┐
            │          一台服务器 (32GB)                     │
            │                                               │
            │  ┌──────────────────────────────────────┐     │
            │  │         CarpAI Server                 │     │
            │  │  ┌──────┐ ┌──────┐ ┌─────────────┐   │     │
            │  │  │Gitea │ │内置   │ │ SonarQube   │   │     │
            │  │  │SDK   │ │规则引擎│ │ MCP 客户端  │   │     │
            │  │  │      │ │(L1)  │ │→ Docker SQ  │   │     │
            │  │  └──────┘ └──────┘ └──────┬──────┘   │     │
            │  │  ┌──────┐ ┌──────┐        │          │     │
            │  │  │测试  │ │Kvrocks│        │          │     │
            │  │  │编排器│ │SDK   │        │          │     │
            │  │  └──────┘ └──────┘        │          │     │
            │  └───────────────────────────┼──────────┘     │
            │                              │                 │
            │  ┌──────────────────────────┼──────────┐     │
            │  │   docker-compose (一键启动)           │     │
            │  │                                       │     │
            │  │  ┌──────┐ ┌──────────┐ ┌──────────┐  │     │
            │  │  │Gitea │ │SonarQube │ │Kvrocks  │  │     │
            │  │  │      │ │ CE LTS   │ │ /Tair    │  │     │
            │  │  └──────┘ └──────────┘ └──────────┘  │     │
            │  │  ┌──────────┐                         │     │
            │  │  │PostgreSQL│                         │     │
            │  │  │  16      │                         │     │
            │  │  └──────────┘                         │     │
            │  └───────────────────────────────────────┘     │
            │                                               │
            │  外部可选（需要时再部署）:                       │
            │  ┌──────────┐                                 │
            │  │MeterSphere│ (MCP 可选)                      │
            │  └──────────┘                                 │
            │                                               │
            │  必须外部部署（web 服务）:                      │
            │  ┌──────┐ ┌──────────┐                       │
            │  │Plane │ │ Bugzilla │                       │
            │  │(MCP) │ │ (MCP)    │                       │
            │  └──────┘ └──────────┘                       │
            └──────────────────────────────────────────────┘

硬件估算:
  一台 32GB 服务器: CarpAI + Gitea + SonarQube + Kvrocks = 可承载 300 人
  部署命令: docker-compose up -d（一键启动全部基础设施）
  SonarQube 额外成本: +2GB RAM, 0 额外部署步骤
  如需 MeterSphere: + 一台 16GB（Java + MySQL + MQ）
```

### 8.4 已定 + 待定技术决策

#### ✅ 跨仓库索引：方案 A — 独立索引 + Kvrocks 聚合（已定）

```
原因:
  5 个项目规模差异大（200 人 vs 4×25 人）
  大项目频繁提交不能阻塞小项目的索引可用性
  两步查询（Kvrocks→目标索引）的 1ms 额外延迟无感知

方案:
  ┌─────────┐  ┌─────────┐  ┌─────────┐
  │smartcity │  │ traffic │  │  agri.. │   ← 各自独立索引，独立构建
  │索引      │  │ 索引    │  │ 索引    │
  └────┬─────┘  └────┬─────┘  └────┬─────┘
       └──────┬──────┴─────────────┘
              │
      ┌───────┴───────┐
      │    Kvrocks    │  ← 只存符号名→仓库+路径的轻量映射
      │  符号 → 仓库    │
      └───────────────┘

查询: Kvrocks 定位仓库 → 目标仓库索引取详情 (≤2ms)
更新: 只重建变更仓库的索引 (200 人的 smartcity 提交不影响 traffic 查询)
```

#### ✅ Agent 池调度：1:1 连接 + 共享推理池（已定）

```
方案 B 变体:
  前端:  每个开发者打开 carpai-desk → 独享 1 个 Agent 会话（1:1 连接）
  后端:  所有 Agent 的推理任务走共享推理池（20~50 个并发槽位）
  调度:  按需分配，空闲槽位自动回收

为什么不是 300 个 Agent 常驻:
  真实并发 ≈ 50~60 人同时需要 Agent
  其余人在开会、吃饭、思考、不需要推理
  300 个常驻 = 浪费 80% 的 GPU/API 资源

架构:
  开发者 001 → Agent会话001 ┐
  开发者 002 → Agent会话002 │
     ...                    ├── 调度器 ──→ 共享推理池 (50 槽位)
  开发者 300 → Agent会话300 ┘               按需分配，用完释放

体验:
  开发者: 打开 carpai-desk 就连上自己的 Agent，零感知
  高峰期: 最多排队 2s（50 个槽位 vs 60 人并发）
  成本:   硬件需求为方案 A 的 1/6
```

#### ✅ Plane 写入权限：事实流自动 + 判断流受控（已定）

```
核心原则: "状态流转 Agent 自动推，结构变动人说行才动"

Agent 自动执行（无需确认）:
  ├── 代码提交 → Task 下自动评论 "已提交 PR #456，关联 commit abc123"
  ├── PR 合并 → Task 状态自动流转: 开发中 → 待审查 → 待测试 → 已完成
  ├── 测试通过 → 关联 Task 标记验收通过
  └── Bug 新建 → 自动在 Plane 创建关联子任务

Agent 受控执行（有限自动 + 人工确认）:
  ├── 新建 User Story          允许自动建，每轮累计 ≤5 个自动，超出停等人工确认，支持回退
  ├── 新建 Epic                ❌ Agent 不可创建（战略级决策）
  ├── 修改工期                  缩短可自动，延长需人工确认
  ├── 改人员分配                一个 Task 最多自动改一次，高亮标识并通知人工，人工可回退或改派
  ├── 删 Task                  需人工确认后才能执行
  └── 改 Sprint 排期           ❌ Agent 不可操作（涉及跨团队协调）

对照表:
  | 操作               | 自动 | 受控 | 禁止 | 规则 |
  |--------------------|:----:|:----:|:----:|------|
  | Task 下加评论       |  ✅  |      |      | |
  | Task 状态流转       |  ✅  |      |      | 开发→审查→测试→完成 单向不可逆 |
  | Bug→建子 Task      |  ✅  |      |      | |
  | 新建 User Story     |      |  ✅  |      | ≤5 个/轮自动，超出停等人工 |
  | 缩短工期            |  ✅  |      |      | 提前完成自动反映 |
  | 延长工期            |      |  ✅  |      | 人工确认 |
  | 改人员分配          |      |  ✅  |      | 每 Task 最多 1 次，高亮通知 |
  | 删 Task            |      |  ✅  |      | 人工确认后执行 |
  | 新建 Epic          |      |      |  ❌  | 战略决策不可委托 |
  | 改 Sprint 排期     |      |      |  ❌  | 跨团队协调不可自动 |
```

---

> v1.0 → 交付测试
> v2.0 → 本文档为产品定义草案，待技术评审后细化
