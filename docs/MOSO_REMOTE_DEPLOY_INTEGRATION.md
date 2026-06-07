# CarpAI ← Moso → dscarp-lapce 部署链 (v3: Lapce 唯一中心)

> 核心原则: **dscarp-lapce 是唯一中心点, CarpAI Server 零直接通信目标服务器**

---

## 架构

```
                         CarpAI Server (只做规划, 零 SSH)
                         ┌─────────────────────────────┐
                         │ Moso MCP (元数据提供者)       │
                         │ • edgeops_list_hosts         │
                         │ • edgeops_get_host_config    │
                         │ • edgeops_deploy_template    │
                         └──────────────┬──────────────┘
                                        │ MCP
                    gRPC ┌──────────────▼──────────────┐
                    ────▶│      dscarp-lapce (IDE)     │◄─── MCP
                         │        唯一中心点            │
                         │                            │
                         │ ┌────────────────────────┐ │
                         │ │ 1. 通过gRPC获取部署方案 │ │
                         │ │ 2. 通过MCP查询Moso主机  │ │
                         │ │ 3. 本地SSH连接目标      │ │
                         │ │ 4. scp上传 + ssh执行    │ │
                         │ │ 5. gRPC上报执行结果     │ │
                         │ └────────────────────────┘ │
                         └──────┬──────────┬──────────┘
                                │ SSH      │ SSH (本地 ~/.ssh/id_rsa)
                         ┌──────▼──┐ ┌─────▼──────┐
                         │  prod-1  │ │  staging-1 │
                         └─────────┘ └────────────┘
```

**CarpAI Server 对目标服务器: 零直接通信**

---

## 数据流 (完整)

```
Step 1: Lapce → gRPC → CarpAI
  请求 GenerateDeploymentPlan(changed_files, branch)

Step 2: CarpAI 内部
  AI Agent: 分析代码变更 → 确定受影响服务
  Moso MCP: edgeops_list_hosts → 获取主机元数据 (不 SSH)
  DeploymentOrchestrator: 生成 DeploymentPlan { steps, targets }

Step 3: CarpAI → gRPC → Lapce
  返回 DeploymentPlan

Step 4: Lapce → MCP → Moso (内部 CarpAI)
  调用 edgeops_get_host_config(host_id) → 获取 SSH 配置模板

Step 5: Lapce → SSH → 目标服务器
  使用本地 SSH key 逐台执行:
  - scp build/carpai-server deploy@10.0.0.1:/opt/carpai/
  - ssh deploy@10.0.0.1 "chmod +x /opt/carpai/carpai-server"
  - ssh deploy@10.0.0.1 "systemctl daemon-reload"
  - ssh deploy@10.0.0.1 "curl -sf localhost:8080/health"

Step 6: Lapce → gRPC → CarpAI
  ReportDeploymentResult { plan_id, host_id, step, success, output }
```

---

## Moso 提供的只读原语

| MCP 工具 | 类型 | 说明 |
|----------|:--:|------|
| `edgeops_list_hosts` | 只读 | 返回主机元数据列表 |
| `edgeops_get_host` | 只读 | 单个主机详情 |
| `edgeops_search_by_tag` | 只读 | 按标签搜索主机 |
| `edgeops_get_host_config` | 只读 | 返回 SSH 配置 (host/port/user, 不含 key) |
| `edgeops_deploy_template` | 只读 | 返回预定义部署模板 |
| `edgeops_list_services` | 只读 | 返回主机上注册的服务列表 |

**Moso 不执行 SSH** — 只提供元数据和模板。

---

## 能力矩阵

| 能力 | CarpAI Server | Moso (MCP) | dscarp-lapce | 目标服务器 |
|------|:--:|:--:|:--:|:--:|
| AI 部署规划 | ✅ | — | — | — |
| 主机元数据 | — | ✅ (只读) | ← | — |
| SSH 连接 | ❌ | ❌ | ✅ | ← |
| scp 文件 | ❌ | ❌ | ✅ | ← |
| systemctl | ❌ | ❌ | ✅ | ← |
| 健康检查 | — | — | ✅ | ← |
| 结果上报 | ← | — | ✅ | — |
