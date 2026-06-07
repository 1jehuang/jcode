# CarpAI ← Moso → dscarp-lapce 远程部署集成链

> 日期: 2026-06-07 | 版本: v2 (修正架构)

---

## 架构（修正后）

```
┌──────────────────────────────────────────────────────────────┐
│                    dscarp-lapce (IDE)                         │
│                                                              │
│  ① 开发者点击 "Deploy" → 触发 gRPC GenerateDeploymentPlan     │
│  ② 接收 DeploymentPlan (步骤、目标、健康检查)                   │
│  ③ 使用本地 SSH key 直接连接目标服务器执行部署                   │
│  ④ 上报结果 gRPC ReportDeploymentResult                       │
│                                                              │
│  ┌──────────────────────────────────────────────────────┐   │
│  │ SSH Client (本地) ──────▶ 目标服务器                    │   │
│  │   • scp 上传文件                                        │   │
│  │   • ssh 执行命令                                        │   │
│  │   • systemctl restart                                  │   │
│  └──────────────────────────────────────────────────────┘   │
└──────────────────────┬───────────────────────────────────────┘
                       │ gRPC (双向)
┌──────────────────────▼───────────────────────────────────────┐
│                CarpAI Server / Enterprise                     │
│                                                              │
│  ┌──────────────────────────────────────────────────────┐   │
│  │  src/deployment.rs → DeploymentOrchestrator           │   │
│  │  • generate_deploy_plan()  AI 生成部署方案              │   │
│  │  • sync_hosts_from_moso()  主机列表同步                 │   │
│  │  • validate_plan()         dry-run 验证               │   │
│  └──────────────┬───────────────────────────────────────┘   │
│                 │ MCP (内部, 同进程/本地)                     │
│  ┌──────────────▼───────────────────────────────────────┐   │
│  │  Moso (MCP Server) — 集成在 CarpAI 内部                │   │
│  │                                                      │   │
│  │  edgeops_* 工具:                                      │   │
│  │  • edgeops_list_hosts    查询主机列表                   │   │
│  │  • edgeops_get_host       主机详情                     │   │
│  │  • edgeops_search_by_tag  按标签搜主机                  │   │
│  │  • edgeops_get_credentials SSH凭证(供IDE使用)          │   │
│  └──────────────────────────────────────────────────────┘   │
│                                                              │
│  ┌──────────────────────────────────────────────────────┐   │
│  │  CarpAI AI Agent                                      │   │
│  │  • 分析代码变更 → 判断受影响的服务                        │   │
│  │  • 查询 Moso 主机 → 确定部署目标                         │   │
│  │  • 生成 DeploymentPlan → 下发 IDE                      │   │
│  └──────────────────────────────────────────────────────┘   │
└──────────────────────────────────────────────────────────────┘
```

**关键原则**:
- **CarpAI Server = 大脑**: AI 分析变更、查询 Moso 主机、生成部署计划
- **Moso = 工具箱**: 提供主机管理、SSH 命令模板等原语
- **dscarp-lapce (IDE) = 双手**: 接收计划，使用本地 SSH key 直接部署
- **SSH 从 Lapce 直连目标**: 代码和数据留在开发者机器，不经 Server 中转

---

## 数据流

```
Step 1: IDE → gRPC → CarpAI Server
  开发者点击 "Deploy", Lapce 通过 gRPC 请求 GenerateDeploymentPlan

Step 2: CarpAI Server → MCP → Moso
  CarpAI 内部调用 edgeops_list_hosts 获取主机列表
  AI Agent 分析代码变更, 确定需要更新的主机

Step 3: CarpAI Server → gRPC → IDE
  返回 DeploymentPlan { targets, steps, health_check, rollback_steps }

Step 4: IDE → SSH → 目标服务器
  Lapce 使用本地 SSH key, 逐台执行 DeployStep:
  - scp 上传构建产物
  - ssh systemctl restart carpai-server
  - curl /health 健康检查

Step 5: IDE → gRPC → CarpAI Server
  上报 ReportDeploymentResult { host_id, step, success, output }
```

---

## Moso 配置

### 在 CarpAI 内部启动 Moso MCP

```yaml
# config/mcp_servers.yaml
moso:
  command: python
  args: ["app.py"]
  env:
    EDGEOPS_MCP_ENABLED: "true"
    EDGEOPS_PORT: "8010"
    AI_API_KEY: ${AI_API_KEY}
    AI_BASE_URL: ${AI_BASE_URL}
  enabled: true
```

### dscarp-lapce 本地需要的

```json
// Lapce settings.json
{
  "carpai.server": "localhost:50051",
  "carpai.deployment.enabled": true,
  "carpai.deployment.ssh_key": "~/.ssh/id_rsa",
  "carpai.deployment.default_user": "deploy"
}
```

---

## 能力矩阵

| 能力 | Moso (内部) | CarpAI Server | dscarp-lapce | 说明 |
|------|:--:|:--:|:--:|------|
| 主机管理 | ✅ | → | ← | Moso 维护主机树, CarpAI 查询, Lapce 展示 |
| AI 部署规划 | — | ✅ | ← | CarpAI AI 分析变更+生成 DeployPlan |
| SSH 执行 | ✅ (原语) | — | ✅ (实际) | Lapce 本地 SSH 直连目标 |
| 文件上传 | ✅ (scp_push) | — | ✅ (scp) | Lapce 本地 scp |
| 服务重启 | ✅ (restart) | — | ✅ (ssh) | Lapce ssh systemctl |
| 健康检查 | — | ✅ (计划) | ✅ (执行) | CarpAI 生成 curl 命令, Lapce 执行 |
| 回滚 | — | ✅ | ✅ | CarpAI 生成回滚步骤, Lapce 执行 |
| 批量部署 | ✅ (host_groups) | ✅ | ✅ | Moso 分组的批量目标 |
