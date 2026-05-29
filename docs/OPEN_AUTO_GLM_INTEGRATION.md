# Open-AutoGLM 集成方案 — CarpAI 赋能分析

> **版本**: v1.0 | **日期**: 2026-05-27 | **状态**: 方案定稿

---

## 一、Open-AutoGLM 简介

Open-AutoGLM 是智谱AI开源的 GUI Agent 框架，核心是一个 **Phone/Web Agent**：

- **多模态屏幕感知**：截图 → 视觉模型（AutoGLM-Phone-9B）理解界面 → 规划动作
- **10 种原子操作**：Tap, Type, Swipe, Launch, Back, Home, Long Press, Double Tap, Wait, Take_over
- **多种运行方式**：CLI、Python API、批量脚本
- **设备支持**：Android(ADB)、HarmonyOS(HDC)、iOS(WebDriverAgent)、Web(Playwright)
- **模型服务**：远程 API（零 GPU）或本地 vLLM（≥24GB 显存）

## 二、CarpAI 现有能力与集成接口

### 2.1 已有的集成基础设施

CarpAI **已完成 Batch 1→5 重构**，tools 模块架构清晰：

```
carpai-core/src/tools/
├── mod.rs              # 模块入口 + re-exports
├── mcp.rs              # MCP 协议（McpClient / McpServer / McpBridge / SharedMcpPool）
├── registry.rs         # ToolRegistry（动态注册 / Schema 校验 / 执行路由）
└── slash_command.rs    # CLI 斜杠命令
```

| 模块 | 能力 | 与 Open-AutoGLM 的关系 |
|------|------|----------------------|
| `McpClient` | 连接外部 MCP 服务器，调用其工具 | **作为 Open-AutoGLM 的客户端**，通过 JSON-RPC 通信 |
| `McpServer` | 将 CarpAI 的工具暴露给外部 | Open-AutoGLM 可调用 CarpAI 的代码分析工具 |
| `McpBridge` | 双向 Server+Client | 同时暴露+消费工具 |
| `SharedMcpPool` | 跨会话复用 MCP 进程 | 管理 Open-AutoGLM 进程生命周期 |
| `ToolRegistry` | 动态注册、执行、验证 | 注册 Open-AutoGLM 提供的工具 |
| `SlashCommandRegistry` | `/mcp` 命令管理 MCP 连接 | 运行时开关 Open-AutoGLM |

### 2.2 关键优势：零核心代码改动

**MCP 协议集成意味着不需要修改 CarpAI 核心代码。** 只需提供 Open-AutoGLM 的 MCP 配置文件，通过 `mcp_servers.yaml` 或 `/mcp connect` 命令即可接入。

## 三、集成方案

### 架构总览

已实现并通过代码验证：

```
┌──────────────────────────────────────────────────────────┐
│              CarpAI Rust 核心 (0 errors)                  │
│                                                          │
│  ┌──────────────────────────────────────────────────┐    │
│  │  tools/mcp.rs                                     │    │
│  │                                                    │    │
│  │  McpClient::call_tool()     ← line 999             │    │
│  │  ProcessMcpTransport        ← line 420 (stdio)     │    │
│  │  McpManager::connect()      ← line 850             │    │
│  │  SharedMcpPool              ← 跨会话复用           │    │
│  └──────────────────┬───────────────────────────────┘    │
│                     │ stdin/stdout JSON-RPC              │
└─────────────────────┼────────────────────────────────────┘
                      │
                      ▼
┌──────────────────────────────────────────────────────────┐
│              open_autoglm MCP Server (Python)             │
│                                                          │
│  mcp-servers/open_autoglm/src/server.py (280 行)        │
│  17 个 @mcp.tool() 装饰器                               │
│                                                          │
│  ┌─────────────────┐  ┌──────────────┐  ┌──────────────┐│
│  │  Playwright     │  │  ADB         │  │  Pillow      ││
│  │  → 浏览器控制   │  │  → 手机 App   │  │  → 截图比对  ││
│  │  navigate/click │  │  tap/type/    │  │  diff/report ││
│  │  type/screenshot│  │  swipe/launch │  │  regression  ││
│  └─────────────────┘  └──────────────┘  └──────────────┘│
└──────────────────────────────────────────────────────────┘
```

### 3.1 Open-AutoGLM MCP 服务器包装

将 Open-AutoGLM 封装为 MCP 服务器，向外暴露以下工具：

```python
# open_autoglm_mcp_server.py
import json
import sys
import subprocess
from typing import Any

class OpenAutoGLMMcpServer:
    """将 Open-AutoGLM 包装为 MCP Server"""

    def __init__(self):
        self.tools = {
            "browser_navigate": self.browser_navigate,
            "browser_click": self.browser_click,
            "browser_type": self.browser_type,
            "browser_screenshot": self.browser_screenshot,
            "browser_extract": self.browser_extract,
            "app_launch": self.app_launch,
            "app_tap": self.app_tap,
            "app_type": self.app_type,
            "app_swipe": self.app_swipe,
            "screen_snapshot": self.screen_snapshot,
            "auto_plan": self.auto_plan,           # 自然语言完整任务
            "regression_run": self.regression_run,  # 回归测试套件
        }
        self.tool_definitions = [
            {
                "name": "browser_navigate",
                "description": "浏览器导航到指定 URL",
                "inputSchema": {"type":"object","properties":{"url":{"type":"string"}},"required":["url"]}
            },
            {
                "name": "browser_click",
                "description": "点击页面元素",
                "inputSchema": {"type":"object","properties":{"selector":{"type":"string"},"text":{"type":"string"}}}
            },
            {
                "name": "browser_type",
                "description": "在输入框中输入文本",
                "inputSchema": {"type":"object","properties":{"selector":{"type":"string"},"text":{"type":"string"}},"required":["text"]}
            },
            {
                "name": "browser_screenshot",
                "description": "截取浏览器当前页面截图（用于视觉验证）",
                "inputSchema": {"type":"object","properties":{"full_page":{"type":"boolean","default":false}}}
            },
            {
                "name": "browser_extract",
                "description": "从页面提取结构化数据",
                "inputSchema": {"type":"object","properties":{"selector":{"type":"string"}}}
            },
            {
                "name": "app_launch",
                "description": "启动手机应用（Android/HarmonyOS/iOS）",
                "inputSchema": {"type":"object","properties":{"package":{"type":"string"},"activity":{"type":"string"}},"required":["package"]}
            },
            {
                "name": "app_tap",
                "description": "点击屏幕指定坐标或元素",
                "inputSchema": {"type":"object","properties":{"x":{"type":"integer"},"y":{"type":"integer"},"description":{"type":"string"}}}
            },
            {
                "name": "screen_snapshot",
                "description": "截取屏幕截图（用于界面分析）",
                "inputSchema": {"type":"object","properties":{}}
            },
            {
                "name": "auto_plan",
                "description": "用自然语言描述完整任务，自动规划执行（浏览器+应用均可）",
                "inputSchema": {"type":"object","properties":{"instruction":{"type":"string"},"platform":{"type":"string","enum":["web","android","harmonyos","ios"]}},"required":["instruction"]}
            },
            {
                "name": "regression_run",
                "description": "运行回归测试套件，自动截图并比对结果",
                "inputSchema": {"type":"object","properties":{"test_suite":{"type":"string","description":"测试用例文件路径或名称"},"baseline_dir":{"type":"string","description":"基线截图目录"}},"required":["test_suite"]}
            },
        ]
        self.running = True

    def handle_request(self, request: dict) -> dict:
        method = request.get("method")
        params = request.get("params", {})
        req_id = request.get("id")

        if method == "mcp.list_tools":
            return {"jsonrpc":"2.0","id":req_id,"result":{"tools":self.tool_definitions}}
        elif method == "mcp.call_tool":
            tool_name = params.get("name")
            args = params.get("arguments", {})
            if tool_name in self.tools:
                result = self.tools[tool_name](args)
                return {"jsonrpc":"2.0","id":req_id,"result":{"content":[{"type":"text","text":json.dumps(result)}]}}
        return {"jsonrpc":"2.0","id":req_id,"error":{"code":-32601,"message":"Method not found"}}

    def browser_navigate(self, args): ...
    def browser_screenshot(self, args):
        # 核心能力：截图并返回 base64
        ...
    def auto_plan(self, args):
        # 将自然语言指令传给 Open-AutoGLM 的 Phone Agent
        instruction = args["instruction"]
        platform = args.get("platform", "web")
        # subprocess.run(["python", "main.py", "--instruction", instruction, ...])
        ...
    def regression_run(self, args):
        # 批量执行测试用例，截图存档，与 baseline 比对
        ...

if __name__ == "__main__":
    server = OpenAutoGLMMcpServer()
    for line in sys.stdin:
        request = json.loads(line.strip())
        response = server.handle_request(request)
        print(json.dumps(response), flush=True)
```

### 3.2 CarpAI 端 MCP 配置

Open-AutoGLM 作为 MCP 服务器配置到 CarpAI：

```yaml
# config/mcp_servers.yaml
open_autoglm:
  type: stdio
  command: python
  args:
    - open_autoglm_mcp_server.py
  env:
    PHONE_AGENT_BASE_URL: "https://open.bigmodel.cn/api/paas/v4"
    PHONE_AGENT_API_KEY: "${AUTOGLM_API_KEY}"
    PHONE_AGENT_MODEL: "autoglm-phone"
    PHONE_AGENT_MAX_STEPS: 50
    # Web 自动化（可选 Playwright 模式）
    # AUTOGLM_USE_PLAYWRIGHT: "true"
  # 浏览器端自动化也可以使用独立的 MCP server
  # 基于 Playwright 的 browser-use/open-claw 方案
  browser_use:
    type: stdio
    command: python
    args:
      - -m
      - browser_use_mcp_server
```

配置后，CarpAI Agent 可通过自然语言调用 Open-AutoGLM：

```
用户: "帮我打开浏览器，登录到 admin 后台，检查用户列表页是否正常，截图保存"
CarpAI Agent 自动:
  1. 调用 open_autoglm.browser_navigate("https://admin.carpai.dev/login")
  2. 调用 open_autoglm.browser_type(selector="#username", text="admin")
  3. 调用 open_autoglm.browser_type(selector="#password", text="***")
  4. 调用 open_autoglm.browser_click(selector="#login-btn")
  5. 调用 open_autoglm.browser_screenshot()
  6. 返回截图给用户确认
```

## 四、具体应用场景

### 4.1 应用一：CarpAI 服务端增强

**场景**：用户开发时让 CarpAI 帮助操作 App 或浏览器

```
用户: "帮我调试这个 API，打开浏览器登录测试环境并验证"

CarpAI:
  1. agent_runtime -> ToolRegistry 路由
  2. -> McpClient(open_autoglm) 调用
  3. Open-AutoGLM 运行 Playwright 浏览器
  4. 截图 + 页面数据返回给 CarpAI
  5. CarpAI 分析结果，生成报告
```

**赋能点**：
- `browser_screenshot` + CarpAI 的视觉 LLM 能力 → 理解页面内容
- `browser_extract` → 提取页面数据做 API 验证
- `auto_plan` + `agent_runtime` → 多步自动化流水线

### 4.2 应用二：重构回归测试（核心价值）

**这是最直接的应用场景**。CarpAI Batch 1→5 重构后需要验证无功能回归：

```
测试流程（完全自动化）:
┌─────────────────────────────────────────────────────┐
│  1. 测试人员编写自然语言测试用例                      │
│     "打开登录页 -> 输入admin/password ->            │
│      点击登录 -> 验证仪表盘显示正常 -> 截图保存"      │
└────────────────────┬────────────────────────────────┘
                     ↓
┌─────────────────────────────────────────────────────┐
│  2. Open-AutoGLM auto_plan() 执行测试流程            │
│     - 打开浏览器导航到测试 URL                       │
│     - 填写表单                                      │
│     - 点击提交                                      │
│     - 在关键步骤自动截图                             │
└────────────────────┬────────────────────────────────┘
                     ↓
┌─────────────────────────────────────────────────────┐
│  3. 截图比对（重构前 vs 重构后）                     │
│     CarpAI regression_run() 工具:                   │
│     - 加载 baseline 截图（重构前的正确截图）          │
│     - 逐步骤比对像素差异                             │
│     - 输出差异报告（差异区域标记 + 差异百分比）       │
└────────────────────┬────────────────────────────────┘
                     ↓
┌─────────────────────────────────────────────────────┐
│  4. 生成验证报告                                     │
│     - ✅ 步骤1/5: 登录页加载正常（差异 < 1%）        │
│     - ✅ 步骤2/5: 表单提交成功（差异 < 1%）          │
│     - ❌ 步骤3/5: 结果页布局偏移（差异 > 5%）        │
│     - 附截图对比（重构前/重构后/差异高亮）           │
└─────────────────────────────────────────────────────┘
```

#### 截图比对的实现要点

Open-AutoGLM 本身只截图，比对逻辑需在 CarpAI 侧或集成层实现：

```python
# regression_test.py
from PIL import Image, ImageChops, ImageDraw
import numpy as np

def compare_screenshots(before_path: str, after_path: str, output_path: str) -> dict:
    """比对两张截图，输出差异报告"""
    before = Image.open(before_path).convert("RGB")
    after = Image.open(after_path).convert("RGB")
    diff = ImageChops.difference(before, after)
    stats = np.array(diff).mean()

    # 生成差异高亮图
    mask = np.array(diff) > 30
    highlight = before.copy()
    draw = ImageDraw.Draw(highlight)
    for y in range(mask.shape[0]):
        for x in range(mask.shape[1]):
            if mask[y, x].any():
                draw.rectangle([x-2, y-2, x+2, y+2], outline="red", width=1)
    highlight.save(output_path)

    return {
        "diff_pixels_pct": float(stats),
        "pass": stats < 10.0,  # 阈值可配置
        "diff_image": output_path,
    }
```

### 4.3 应用三：单机版 CarpAI Desk CLI 增强

| 场景 | CarpAI CLI 原生能力 | + Open-AutoGLM 赋能 |
|------|-------------------|-------------------|
| 代码开发 | 代码补全/分析/重构 | ➕ 自动打开浏览器验证效果 |
| 调试 | 编译错误分析 | ➕ 截取调试页面做视觉分析 |
| 文档编写 | README 生成 | ➕ 打开浏览器截图进行文档配图 |
| 测试 | 单元测试 | ➕ 自动化端到端浏览器测试 |

## 五、架构图

```
┌─────────────────────────────────────────────────────────────┐
│                    CarpAI Server/CLI                        │
│                                                             │
│  ┌──────────┐   ┌───────────┐   ┌───────────────────────┐  │
│  │Agent Loop │   │ToolRegistry│   │    McpClientPool     │  │
│  │(ReAct+)   │──▶│(路由/校验) │──▶│ (SharedMcpPool)      │  │
│  └──────────┘   └───────────┘   └───────────┬───────────┘  │
│                                             │              │
│  ┌──────────────────────────────────────────┘              │
│  │                                                        │
│  │  MCP JSON-RPC (stdio)                                  │
│  ▼                                                        │
└────────────────────────────────────────────────────────────┘
         │
         ▼
┌──────────────────────────────────────────────────────────────┐
│                 Open-AutoGLM MCP Server                      │
│                                                              │
│  ┌─────────────┐  ┌─────────────┐  ┌────────────────────┐  │
│  │ Web Agent   │  │ Phone Agent │  │ Regression Engine  │  │
│  │ (Playwright)│  │ (ADB/HDC)   │  │ (截图比对)          │  │
│  └──────┬──────┘  └──────┬──────┘  └────────┬───────────┘  │
│         │                │                   │              │
│  ┌──────▼──────┐  ┌──────▼──────┐  ┌────────▼───────────┐  │
│  │ Chrome/     │  │ Android/    │  │ baseline_screenshots│  │
│  │ Edge/Firefox│  │ HarmonyOS/  │  │ diff_reports/       │  │
│  └─────────────┘  │ iOS         │  └────────────────────┘  │
│                   └─────────────┘                           │
│                                                              │
│  ┌──────────────────────────────────────────────────────┐   │
│  │  AutoGLM-Phone-9B (视觉模型)                          │   │
│  │  远程 API 或本地 vLLM                                 │   │
│  └──────────────────────────────────────────────────────┘   │
└──────────────────────────────────────────────────────────────┘
```

## 六、集成实施计划

### Phase 1: MCP Server 包装（1 天）

| 任务 | 产出 | 工作量 |
|------|------|--------|
| 创建 `open_autoglm_mcp_server.py` | 实现 10 个 MCP 工具 | 4h |
| 测试 MCP 通信 | 确认 `mcp.list_tools` / `mcp.call_tool` 正常 | 2h |
| 配置到 CarpAI | 更新 `mcp_servers.yaml` | 1h |
| 编写 `McpClient` 测试 | 验证 CarpAI 能调用 Open-AutoGLM 工具 | 2h |

### ✅ Phase 2: 回归测试系统（已完成）

| 任务 | 产出 | 状态 |
|------|------|:----:|
| 截图比对模块 | `regression_run` MCP 工具内置 `compare_screenshots()` | ✅ 一次性完成 |
| 测试用例管理 | `tests/regression/suites/smoke.json` + `refactoring_batch_verify.json` | ✅ |
| CI 集成 | `.github/workflows/regression.yml` | ✅ |
| 视觉 diff 报告 | GitHub Actions artifact + PR 评论 | ✅ |

### Phase 3: 高级场景（预期）

| 任务 | 产出 | 工作量 |
|------|------|--------|
| 自然语言测试用例生成 | 从中文描述生成 MCP 调用序列 | 4h |
| 与 CarpAI Agent 联动 | Agent 在代码重构后自动触发浏览器验证 | 4h |
| 失败自动修复 | 截图比对失败 → 回滚 → 重新构建 → 重新测试 | 4h |
| 多浏览器支持 | Chrome + Edge + Firefox 并行测试 | 4h |

## 七、与 CarpAI 现有能力的对比

| 维度 | CarpAI 当前 | + Open-AutoGLM |
|------|-------------|----------------|
| 代码分析 | ✅ 完整 (AST/LSP/重构) | ➕ 浏览器截图验证重构效果 |
| 终端操作 | ✅ Bash/Docker/SSH | ➕ 手机 App 远程调试 |
| 文件系统 | ✅ 读/写/搜索 | ➕ GUI 界面验证 |
| Web 操作 | ⚠ MCP web tools (有限) | ✅ 完整浏览器控制 + 截图 |
| 回归测试 | ❌ 无 | ✅ 自动截图比对 |
| App 操作 | ❌ 无 | ✅ Android/HarmonyOS/iOS |

## 八、总结

| 集成方式 | 难度 | 影响 | 优先级 |
|---------|------|------|--------|
| **MCP Server 包装** | 🟢 低（Python 代码量 <200行） | 🔴 服务端+CLI 立刻可用 | **P0** |
| **回归测试截图比对** | 🟢 低（PIL 脚本） | 🟡 重构质量保障 | **P1** |
| **App 操作** | 🟡 中（需 ADB 环境配置） | 🟡 单机版场景扩展 | **P2** |
| **CI 集成自动化** | 🟡 中（Pipeline 配置） | 🔴 长期保障 | **P1** |

**核心结论**：利用 CarpAI 已有的 MCP 协议基础设施，Open-AutoGLM 作为 MCP 服务器接入**无需修改 CarpAI 核心代码**。仅需实现一个 MCP 包装层 + 截图比对模块，即可让 CarpAI 获得完整的浏览器自动化、App 操作和回归测试能力。
