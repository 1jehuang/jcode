# CarpAI ← Moso ← SSH 远程部署集成链

> 日期: 2026-06-07 | 版本: v1.0

---

## 集成架构

```
┌─────────────────────────────────────────────────────────────┐
│                     dscarp-lapce (IDE)                       │
│              Rust 编辑器 → MCP Client → CarpAI Server        │
└────────────────────────┬────────────────────────────────────┘
                         │ MCP / REST
┌────────────────────────▼────────────────────────────────────┐
│                  CarpAI Server / Enterprise                  │
│                                                            │
│  ┌──────────────────────────────────────────────────────┐  │
│  │  src/deployment.rs  ←  DeploymentEngine              │  │
│  │  • remote_deploy()  — 代码远程部署                     │  │
│  │  • batch_restart()  — 批量服务重启                     │  │
│  │  • run_remote_command() — SSH 远程命令                 │  │
│  └──────────────────┬───────────────────────────────────┘  │
│                     │ MCP Client                            │
└─────────────────────┼───────────────────────────────────────┘
                      │ JSON-RPC (via mcp_servers.yaml)
┌─────────────────────▼───────────────────────────────────────┐
│                   Moso (Moso Bamboo)                         │
│              FastAPI + paramiko + xterm.js                   │
│                                                            │
│  MCP Tools (edgeops_*):                                    │
│  • edgeops_run_command  — SSH 远程执行命令                  │
│  • edgeops_run_script   — 推送并执行脚本                     │
│  • edgeops_scp_push     — SCP 文件推送                     │
│  • edgeops_restart      — 远程服务重启                      │
│                                                            │
│  Host Management: 树形分组、标签、搜索                      │
│  WebSocket Terminal: xterm.js 实时终端                      │
│  Cron Tasks: 定时/批量自动化                                 │
└─────────────────────┬───────────────────────────────────────┘
                      │ SSH (paramiko)
┌─────────────────────▼───────────────────────────────────────┐
│              目标服务器 (Production / Staging)                │
│   • Linux x86_64 / ARM64                                    │
│   • Docker / systemd                                        │
│   • CPU / GPU 推理                                          │
└─────────────────────────────────────────────────────────────┘
```

---

## 配置步骤

### 1. 部署 Moso

```bash
# 克隆并启动 Moso
cd /opt
git clone https://github.com/messageloop2025/Moso.git
cd Moso
docker compose up -d
# 默认 http://localhost:8010
```

### 2. 配置 CarpAI MCP

已在 `config/mcp_servers.yaml` 中添加:
```yaml
moso:
  command: python
  args: ["app.py"]
  env:
    EDGEOPS_MCP_ENABLED: "true"
    EDGEOPS_PORT: "8010"
  enabled: true
```

### 3. CarpAI 中使用

```rust
// 远程部署代码到多台服务器
use crate::deployment::{remote_deploy, DeploymentTarget};

let targets = vec![
    DeploymentTarget { host_id: "prod-1".into(), host_name: "生产服务器1".into(), ... },
    DeploymentTarget { host_id: "prod-2".into(), host_name: "生产服务器2".into(), ... },
];

let report = remote_deploy(targets, vec!["./target/release/carpai-server".into()]).await?;
println!("部署完成: {}/{} 主机成功", report.success_count, report.total_hosts);
```

---

## 对 dscarp-lapce 的赋能

CarpAI Server 通过 MCP 协议向上游 IDE 暴露部署能力:

```
dscarp-lapce 用户点击 "Deploy" 
  → Lapce MCP Client 调用 CarpAI Server
    → CarpAI DeploymentEngine.deploy()
      → Moso MCP edgeops_scp_push + edgeops_restart
        → SSH 部署到目标服务器
```

### Lapce 集成配置

在 Lapce 的 MCP 配置中添加:
```json
{
  "mcpServers": {
    "carpai-deploy": {
      "command": "carpai",
      "args": ["serve", "--mcp"],
      "env": {
        "CARPAI_DEPLOY_MODE": "true"
      }
    }
  }
}
```

---

## 能力矩阵

| 能力 | Moso | CarpAI Bridge | dscarp-lapce |
|------|:--:|:--:|:--:|
| SSH 远程命令 | ✅ | ✅ | ✅ |
| 代码文件推送 | ✅ | ✅ | ✅ |
| 批量部署 (多主机) | ✅ | ✅ | ✅ |
| 服务重启 | ✅ | ✅ | ✅ |
| WebSocket 终端 | ✅ | — | — |
| 定时任务 | ✅ | — | — |
| 主机分组管理 | ✅ | — | — |
| 部署回滚 | ❌ | ✅ (via git) | ✅ |
| 健康检查 | — | ✅ | ✅ |
