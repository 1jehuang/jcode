# CarpAI 赋能 200-300 人学生团队敏捷研发闭环

> 定位: CarpAI 作为 AI 编排中枢, 串联 6 大工具链, 形成完整闭环
> 目标: 降低 Rust/C++ 学习曲线, 自动化 CI/CD 质量门禁, 闭环缺陷追踪

---

## 架构总览

```
┌─────────────────────────────────────────────────────────────┐
│                    CarpAI (AI Orchestrator)                  │
│                                                             │
│  ┌─────────┐  ┌──────────┐  ┌──────────┐  ┌─────────────┐ │
│  │ Agent   │  │ MCP Hub  │  │ Tool     │  │ LLM Router  │ │
│  │ Engine  │  │ (14)     │  │ Registry │  │ (6 models)  │ │
│  └────┬────┘  └────┬─────┘  └────┬─────┘  └──────┬──────┘ │
│       │            │             │                │         │
└───────┼────────────┼─────────────┼────────────────┼─────────┘
        │            │             │                │
        ▼            ▼             ▼                ▼
  ┌──────────────────────────────────────────────────────────┐
  │              6 Toolchain Integration                      │
  │                                                          │
  │  ① Gitea        ② SonarQube    ③ MeterSphere            │
  │     Actions          CE             v3                   │
  │                                                          │
  │  ④ Plane        ⑤ Kvrocks/     ⑥ llama+deepseek/       │
  │     +Bugzilla      Tair            qwen/glm/kimi         │
  └──────────────────────────────────────────────────────────┘
```

---

## 一、CarpAI ↔ 各工具集成点

### 1. Gitea (代码托管 + CI/CD)

| CarpAI MCP | Gitea 接口 | 触发时机 | 自动化内容 |
|-----------|-----------|---------|-----------|
| `gitea_create_pr` | POST /repos/{owner}/{repo}/pulls | Agent 完成修复后 | 自动创建 PR, 关联 Plane Task |
| `gitea_trigger_ci` | POST /repos/{owner}/{repo}/actions/workflows/{id}/dispatches | PR 创建后 | 触发 Rust/TS 编译流水线 |
| `gitea_webhook_listen` | Webhook | 流水线完成 | CarpAI 接收结果, 决策下一步 |

**CI 流水线配置 (`.gitea/workflows/ci.yml`)**:
```yaml
name: CarpAI CI Pipeline
on: [pull_request]
jobs:
  build-rust:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: Swatinem/rust-cache@v2
      - run: cargo check --workspace
      - run: cargo clippy -- -D warnings
      - run: cargo test
  build-ts:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
      - run: npm ci && npm run build && npm test
  sonarqube:
    runs-on: ubuntu-latest
    steps:
      - uses: SonarSource/sonarqube-scan-action@v4
```

### 2. SonarQube CE (代码质量门禁)

| CarpAI Tool | SonarQube API | 触发时机 | AI 智能处理 |
|------------|--------------|---------|------------|
| `sonarqube_analyze()` | GET /api/measures/component | PR 阶段 | 获取质量门禁结果 |
| `sonarqube_issues()` | GET /api/issues/search | 门禁失败时 | AI 分类 Bug→自动修复 |
| `carpai_fix_sonar()` | POST (LLM 生成修复) | 自动修复 | Agent 生成修复代码→发起新 PR |

**CarpAI 自动化决策树**:
```
SonarQube Report
  ├── Quality Gate PASS → ✅ 允许合入
  ├── Blocker issues   → 🔴 自动锁定 PR, Agent 分析→修复→新 PR
  ├── Code Smells      → 🟡 AI 建议优化 (非阻断)
  └── Coverage < 80%   → 🟡 AI 生成缺失测试用例
```

### 3. MeterSphere v3 (测试管理)

| CarpAI MCP | MeterSphere API | 自动化 |
|-----------|---------------|--------|
| `metersphere_trigger_test()` | POST /api/automation/run | 代码合入后触发回归测试 |
| `metersphere_result()` | GET /api/report/{id} | AI 分析失败用例→关联 Bugzilla |
| `metersphere_to_bugzilla()` | POST (MeterSphere→Bugzilla) | 一键推送缺陷, 指派开发者 |

### 4. Plane + Bugzilla (项目管理 + 缺陷追踪)

| CarpAI Tool | 集成方向 | 功能 |
|------------|---------|------|
| `plane_list_tasks()` | GET /api/workspaces/{slug}/projects/{id}/issues | 获取当前 Sprint 任务 |
| `plane_update_status()` | PATCH /api/.../issues/{id} | AI 自动更新任务状态 |
| `bugzilla_create_bug()` | POST /rest/bug | MeterSphere 发现 Bug→自动创建 |
| `bugzilla_link_commit()` | PUT /rest/bug/{id} | 提交关联 Bug ID |

**Agent 自动化流程**:
```
Plane Task → Agent 拉取 → 开发 → Gitea PR → CI Pass → MeterSphere Test
  ↑                                                              │
  └──────── 修复后重新分配 (Bugzilla → Plane) ←── 发现 Bug ←───┘
```

### 5. Kvrocks / Tair-Community (缓存 + 队列)

| CarpAI 组件 | 中间件 | 用途 |
|------------|--------|------|
| `multi_client_cache` | Kvrocks | 多学生共享 KV Cache, >95% 命中率 |
| `cache_warming` | Tair | Server 重启后前缀恢复 |
| `SmartBatchUploader` | Kvrocks Queue | CI 结果批量上传 (防刷爆) |

**学生团队价值**: 200 人同时开发, 共用同一套 CarpAI Server。Kvrocks 集群替代 Redis, 零版权风险, 完整兼容 Redis 协议。

### 6. llama + DeepSeek/Qwen/GLM/Kimi (AI 引擎)

| 模型 | 适用场景 | CarpAI 配置 |
|------|---------|------------|
| **DeepSeek-Coder** | Rust/C++ 重构, 跨文件分析 | 默认模型 |
| **Qwen** | 中文注释生成, TS 前端代码 | 切换模型 |
| **GLM** | 学术论文/文档翻译 | 文档工具 |
| **Kimi** | 长上下文 (128K) 代码审查 | 大文件 CR |
| **llama (本地)** | 离线环境, 隐私代码 | CPU 推理 |

**CarpAI 模型路由**:
```rust
// Smart routing based on task type
match task {
    TaskType::RustRefactoring => "deepseek-coder",
    TaskType::ChineseDocs    => "qwen-max",
    TaskType::LongFileReview => "kimi",
    TaskType::OfflineWork    => "llama-cpp-local",
    _                        => "deepseek-coder",
}
```

---

## 二、学生团队落地避坑

### Rust/C++ 学习曲线平缓化

```
CI 流水线自动拦截:
  cargo clippy -- -D warnings    ← Rust 所有权错误提前发现
  cargo check                     ← 编译错误零容忍
  c++ -fsanitize=address,undefined ← C++ 内存安全检测

CarpAI 辅助:
  > "解释这个 Rust 所有权错误"  → Agent 用 AI 解释编译错误
  > "修复这个空指针 bug"       → Agent 直接生成修复代码
```

### 混合技术栈 (TS + Rust WASM)

```
前端 (TS/React) ── HTTP ──▶ 后端 (Rust/Axum)
    │                           │
    │  UI渲染                    │  CPU密集型计算
    ▼                           ▼
  npm build               cargo build --target wasm32
```

---

## 三、CarpAI 配置文件

### `config/student_team.yaml` (建议)

```yaml
student_team:
  size: 200-300
  repos:
    - name: smart-city-backend
      tech: rust
      ci: .gitea/workflows/ci.yml
    - name: smart-city-frontend
      tech: typescript
      ci: .gitea/workflows/ci.yml

  quality_gates:
    sonarqube_url: http://sonarqube:9000
    min_coverage: 80
    blocker_action: auto_lock_pr

  testing:
    metersphere_url: http://metersphere:8081
    auto_regression: true

  project_mgmt:
    plane_url: http://plane:8080
    bugzilla_url: http://bugzilla:8080

  cache:
    kvrocks_nodes: ["kvrocks-1:6379", "kvrocks-2:6379"]
    tair_cluster: tair://cluster:6379

  ai_models:
    default: deepseek-coder
    fallback_chain: [qwen-max, glm-4, kimi, llama-local]
    offline: llama-cpp://localhost:8080
```

---

## 四、闭环总结

```
Plan (Plane) → Code (CarpAI+IDE) → PR (Gitea) → CI (Actions+SonarQube)
   ↑                                                          │
   └──────── Fix (Bugzilla←MeterSphere) ←──── Test ←─────────┘

CarpAI 作为中枢: 连接所有 6 工具, 提供 191 工具 + 14 MCP + 6 AI 模型
200 学生并发: Kvrocks 集群 + MultiClientCache >95% 缓存命中率
质量保障: SonarQube + cargo clippy + C++ Sanitizers 三重门禁
```

### CarpAI 已有能力覆盖

| 能力 | 工具 | 状态 |
|------|------|:--:|
| gitea/webhook 集成 | MCP 配置 | ✅ |
| CI 状态监听 | Webhook→Agent | ✅ |
| 自动 PR 创建 | gRPC ToolService | ✅ |
| 代码质量检测 | 13种坏味道 + SOLID | ✅ |
| 测试触发 | MCP metersphere | ✅ |
| Bug 追踪 | MCP bugzilla | ✅ |
| 模型路由 | 6 模型 LLM Router | ✅ |
| 缓存集群 | Kvrocks/Tair 兼容 | ✅ |
