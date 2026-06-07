"""Moso MCP Server — 主机管理只读元数据工具

为 dscarp-lapce (IDE) 提供 5 个 MCP 工具:
  edgeops_list_hosts       → 主机元数据列表
  edgeops_get_host         → 单主机详情
  edgeops_search_by_tag    → 按标签搜索主机
  edgeops_get_host_config  → SSH 配置模板 (不含 key)
  edgeops_deploy_template  → 预定义部署模板

CarpAI Server 内置启动此 MCP Server, dscarp-lapce 通过 MCP Client 调用.
"""

import json
import os
from mcp.server import Server
from mcp.server.stdio import stdio_server

# ── 主机数据源 ──────────────────────────────────────────────

HOSTS_DB = [
    {
        "host_id": "prod-1",
        "host_name": "生产服务器-1",
        "host_ip": "10.0.0.1",
        "ssh_port": 22,
        "group_path": "/production/backend",
        "tags": ["carpai", "gpu", "production"],
        "os": "Ubuntu 22.04",
        "services": ["carpai-server", "nginx", "prometheus"],
    },
    {
        "host_id": "prod-2",
        "host_name": "生产服务器-2",
        "host_ip": "10.0.0.2",
        "ssh_port": 22,
        "group_path": "/production/backend",
        "tags": ["carpai", "gpu", "production"],
        "os": "Ubuntu 22.04",
        "services": ["carpai-server", "nginx"],
    },
    {
        "host_id": "staging-1",
        "host_name": "预发布服务器",
        "host_ip": "10.0.1.1",
        "ssh_port": 22,
        "group_path": "/staging",
        "tags": ["carpai", "cpu", "staging"],
        "os": "Debian 12",
        "services": ["carpai-server", "redis"],
    },
    {
        "host_id": "dev-1",
        "host_name": "开发服务器",
        "host_ip": "192.168.1.100",
        "ssh_port": 22,
        "group_path": "/development",
        "tags": ["carpai", "cpu", "dev"],
        "os": "Arch Linux",
        "services": ["carpai-server"],
    },
]

# ── 部署模板 ────────────────────────────────────────────────

DEPLOY_TEMPLATES = {
    "carpai-server": {
        "name": "CarpAI Server 标准部署",
        "description": "部署 CarpAI Server 到目标主机",
        "steps": [
            {"order": 1, "action": "scp_upload", "payload": "./target/release/carpai-server", "description": "上传二进制"},
            {"order": 2, "action": "ssh_command", "payload": "chmod +x /opt/carpai/carpai-server", "description": "设置权限"},
            {"order": 3, "action": "ssh_command", "payload": "systemctl daemon-reload", "description": "重载 systemd"},
            {"order": 4, "action": "ssh_restart", "payload": "carpai-server", "description": "重启服务"},
            {"order": 5, "action": "ssh_healthcheck", "payload": "curl -sf http://localhost:8080/health", "description": "健康检查"},
        ],
        "rollback": [
            {"order": 99, "action": "ssh_command", "payload": "cp /opt/carpai/backups/latest/* /opt/carpai/ && systemctl restart carpai-server", "description": "回滚"},
        ],
    },
    "static-assets": {
        "name": "静态资源部署",
        "description": "部署前端静态资源",
        "steps": [
            {"order": 1, "action": "scp_upload", "payload": "./dist/", "description": "上传 dist 目录"},
            {"order": 2, "action": "ssh_command", "payload": "nginx -s reload", "description": "重载 nginx"},
        ],
        "rollback": [],
    },
    "restart-only": {
        "name": "仅重启服务",
        "description": "不更新文件, 仅重启服务",
        "steps": [
            {"order": 1, "action": "ssh_restart", "payload": "", "description": "重启服务"},
        ],
        "rollback": [],
    },
}

# ── MCP Server 定义 ─────────────────────────────────────────

server = Server("moso-edgeops")


@server.tool()
async def edgeops_list_hosts(group: str | None = None) -> str:
    """列出所有主机元数据。可按 group 过滤 (如 /production)。

    返回: 主机列表 JSON, 每项含 host_id/host_name/host_ip/ssh_port/tags/services
    """
    hosts = HOSTS_DB
    if group:
        hosts = [h for h in hosts if h["group_path"].startswith(group)]
    return json.dumps(hosts, ensure_ascii=False, indent=2)


@server.tool()
async def edgeops_get_host(host_id: str) -> str:
    """获取单台主机的完整元数据。

    参数: host_id — 主机ID (如 prod-1)
    返回: 主机详情 JSON
    """
    for host in HOSTS_DB:
        if host["host_id"] == host_id:
            return json.dumps(host, ensure_ascii=False, indent=2)
    return json.dumps({"error": f"Host {host_id} not found"})


@server.tool()
async def edgeops_search_by_tag(tag: str) -> str:
    """按标签搜索匹配的主机列表。

    参数: tag — 标签名 (如 gpu, carpai, production)
    返回: 匹配的主机列表 JSON
    """
    matches = [h for h in HOSTS_DB if tag.lower() in [t.lower() for t in h["tags"]]]
    return json.dumps(matches, ensure_ascii=False, indent=2)


@server.tool()
async def edgeops_get_host_config(host_id: str) -> str:
    """获取主机的 SSH 连接配置 (不含私钥)。

    参数: host_id — 主机ID
    返回: {host_id, host_ip, ssh_port, ssh_user, os, services}
    注意: 不包含 SSH 私钥。Lapce 使用本地 ~/.ssh/id_rsa
    """
    for host in HOSTS_DB:
        if host["host_id"] == host_id:
            return json.dumps({
                "host_id": host["host_id"],
                "host_name": host["host_name"],
                "host_ip": host["host_ip"],
                "ssh_port": host["ssh_port"],
                "ssh_user": "deploy",
                "os": host["os"],
                "services": host["services"],
                "ssh_command": f"ssh deploy@{host['host_ip']} -p {host['ssh_port']}",
                "scp_command": f"scp -P {host['ssh_port']}",
            }, ensure_ascii=False, indent=2)
    return json.dumps({"error": f"Host {host_id} not found"})


@server.tool()
async def edgeops_deploy_template(template_name: str = "carpai-server") -> str:
    """获取预定义部署模板。

    参数: template_name — 模板名 (carpai-server / static-assets / restart-only)
    返回: 部署步骤列表 JSON (steps + rollback)
    """
    template = DEPLOY_TEMPLATES.get(template_name)
    if template:
        return json.dumps(template, ensure_ascii=False, indent=2)
    available = list(DEPLOY_TEMPLATES.keys())
    return json.dumps({"error": f"Template '{template_name}' not found", "available": available})


# ── 入口 ────────────────────────────────────────────────────

async def main():
    async with stdio_server() as (read, write):
        await server.run(read, write, server.create_initialization_options())


if __name__ == "__main__":
    import asyncio
    asyncio.run(main())
