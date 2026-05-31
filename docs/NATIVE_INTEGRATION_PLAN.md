# CarpAI + 原生 Ruflo + 原生 Parallax 集成方案

## 当前状态

```
CarpAI 目前使用的是自己实现的 Ruflo 和 Parallax：

crates/carpai-unified-scheduler/
├── goap_planner.rs     ← CarpAI 自己写的 GOAP（非原生 Ruflo）
├── unified_queue.rs     ← CarpAI 自己写的任务队列
├── layer_allocator.rs   ← CarpAI 自己写的层分配
└── request_router.rs    ← CarpAI 自己写的请求路由

crates/carpai-server/src/enterprise/
├── distributed.rs       ← CarpAI 自己写的分布式调度
└── parallax_pipeline.rs ← CarpAI 自己写的推理管道（刚写的）
```

## 目标架构

```
CarpAI Server（控制面）
  ├─ UnifiedScheduler    ← 保留（任务优先级 + SessionAffinity）
  ├─ Auth + Audit + Quota ← 保留（企业功能）
  ├─ parallax_adapter    ← 新增：调用原生 Parallax API
  └─ ruflo_adapter       ← 新增：调用原生 Ruflo MCP

GradientHQ/parallax（数据面 — 分布式推理）
  ├─ P2P 集群 + GPU 后端
  └─ 通过 HTTP/gRPC 被 CarpAI 调用

Ruflo（规划面 — 软件工程）
  ├─ GOAP 任务分解
  └─ 通过 MCP 协议被 CarpAI 调用
```

## 具体步骤

### Step 1：安装原生 Parallax 和 Ruflo

```bash
# Parallax（网吧 8 台 + 办公室 GPU 机）
cd /opt
git clone https://github.com/GradientHQ/parallax.git
cd parallax
pip install -e .

# Ruflo（办公室主机，和 CarpAI Server 同机）
npm install -g ruflo
# 或
git clone https://github.com/ruflo-ai/ruflo.git
```

### Step 2：配置 Ruflo 指向 Parallax

```yaml
# ~/.ruflo/config.yaml
llm:
  provider: parallax
  parallax:
    endpoint: http://localhost:9090    # Parallax Master 地址
    model: qwen-coder-7b

parallax:
  master: 办公室主机:9090
  workers:
    - 网吧1:9090
    - 网吧2:9090
    # ...
```

### Step 3：创建 CarpAI 适配层

CarpAI 调用原生 Ruflo/Parallax 的唯一入口：

```rust
// crates/carpai-server/src/adapters/parallax_adapter.rs
pub struct ParallaxAdapter {
    master_url: String,
}

impl ParallaxAdapter {
    /// 调用原生 Parallax 启动分布式推理
    pub async fn infer(&self, model: &str, prompt: &str) -> Result<String> {
        // POST http://parallax-master:9090/infer
        // 原生 Parallax 自动处理层分配 + P2P 传输
    }
}

// crates/carpai-server/src/adapters/ruflo_adapter.rs  
pub struct RufloAdapter {
    mcp_endpoint: String,
}

impl RufloAdapter {
    /// 通过 MCP 协议调用 Ruflo 做任务规划
    pub async fn plan_task(&self, goal: &str) -> Result<TaskPlan> {
        // MCP message → Ruflo → GOAP A* → 返回步骤列表
    }
}
```

### Step 4：替换 CarpAI 的推理路径

```rust
// openai_routes.rs — chat_completions_handler 中
// 之前：ParallaxPipeline::execute() ← CarpAI 自己写的
// 现在：parallax_adapter.infer()     ← 调用原生 Parallax

let text = match state.parallax_adapter.infer(&model, &prompt).await {
    Ok(result) => result,
    Err(_) => {
        // 回退：本地 llama.cpp（Parallax 不可用时）
        provider.complete(internal_request).await?.text
    }
};
```

## 文件改动清单

| 操作 | 文件 | 说明 |
|------|------|------|
| ✅ 保留 | `crates/carpai-unified-scheduler/` | 调度逻辑 + 优先级 + SessionAffinity |
| ✅ 保留 | `crates/carpai-server/src/enterprise/` | 企业功能（auth/audit/quota） |
| 🆕 新建 | `crates/carpai-server/src/adapters/` | Parallax/Ruflo 适配器 |
| 🔧 修改 | `openai_routes.rs` | adapter.infer() 替换 ParallaxPipeline |
| ❌ 移除 | `parallax_pipeline.rs` | 被原生 Parallax 替代 |
| ❌ 移除 | `parallax_worker.rs` | ← carpai-server 中的版本 |
| ⚠️ 可选 | `distributed.rs` | 保留作为 fallback，或完全移除 |
| ⚠️ 可选 | `crates/parallax-worker/` | 独立 Worker 可保留也可移除 |

## 升级路径

```
Phase 1（今天）：
  - 创建 adapters/ 目录 + parallax_adapter.rs + ruflo_adapter.rs
  - openai_routes 优先调用原生 Parallax，失败回退到本地 llama.cpp

Phase 2（部署时）：
  - 在 8 台网吧机器上安装原生 Parallax Worker
  - 在办公主机上安装原生 Parallax Master + Ruflo
  - 配置 Ruflo → Parallax 的 LLM 接口

Phase 3（稳定后）：
  - 移除 CarpAI 自己写的 Parallax 实现
  - 保留 adapters 作为唯一接口
```

## 好处

1. **Ruflo/Parallax 官方更新 → 替换源码文件夹 → 重启 → CarpAI 零改动**
2. **CarpAI 专注控制面：调度 + 企业功能 + 审计**
3. **不再重复造轮子：GPU 推理 / P2P 网络 / GOAP 规划都有成熟方案**
4. **Adapter 模式隔离依赖：不管原生 Ruflo/Parallax 怎么变，适配器统一接口**
