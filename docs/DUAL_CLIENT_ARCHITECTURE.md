# CarpAI 双客户端架构 — deepseek-carp + dscarp-lapce

> 日期: 2026-06-07

---

## 架构

```
         deepseek-carp ──┐                ┌── dscarp-lapce
              │           │                │        │
              │      gRPC/MCP          gRPC/MCP    │
              │           │                │        │
              ▼           ▼                ▼        │
         ┌─────────────────────────────┐           │
         │      CarpAI Server           │           │
         │  ┌────────────────────────┐ │           │
         │  │ AI Planning             │ │           │
         │  │ DeploymentOrchestrator  │ │           │
         │  │ Moso MCP (元数据)       │ │           │
         │  └────────────────────────┘ │           │
         └─────────────────────────────┘           │
                                                    │
         deepseek-carp ──SSH──▶ prod-1 ──SSH──▶ prod-2
                                                    │
         dscarp-lapce  ──SSH──▶ staging-1          │
                                      ◀─────────────┘
```

## 角色分工

| 组件 | 角色 | 连接方式 |
|------|------|---------|
| **CarpAI Server** | AI 大脑 — 规划部署方案 | 被动服务 |
| **deepseek-carp** | AI IDE 客户端 | gRPC→Server, SSH→prod |
| **dscarp-lapce** | 代码编辑器客户端 | gRPC→Server, SSH→staging |
| **Moso MCP** | 主机元数据 | Server 内置 MCP |
| **prod-1/2** | 生产环境 | SSH 从 deepseek-carp |
| **staging-1** | 预发布环境 | SSH 从 dscarp-lapce |

## 关键原则

1. **Server 不连任何目标** — 零 SSH 到 prod/staging
2. **各自用自己的 SSH key** — deepseek-carp 和 dscarp-lapce 独立鉴权
3. **共享 Moso 元数据** — 主机列表是只读的，两者通过同一个 CarpAI Server 获取
4. **独立的部署范围** — deepseek-carp 负责 prod, dscarp-lapce 负责 staging

## 共享代码

两个客户端都使用 `carpai` crate 中的:
- `src/moso_bridge.rs` — `SshExecutor` + `deploy_by_tag()`
- `src/deployment.rs` — `DeploymentPlan` + `DeployStep` 类型
- `McpCaller` trait — 各自实现
