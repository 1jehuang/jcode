# Open-AutoGLM MCP Server

为 CarpAI 提供 Web 浏览器自动化和移动 App 操作能力。

## 快速开始

```bash
# 1. 安装依赖
pip install -r ../requirements.txt
pip install playwright && playwright install chromium

# 2. 启动 MCP server（CarpAI 会自动管理，也可手动测试）
python src/server.py

# 3. 配置 CarpAI（已在 config/mcp_servers.yaml 中添加）
# 重启 CarpAI 后自动连接
```

## 环境变量

| 变量 | 必需 | 默认值 | 说明 |
|------|------|--------|------|
| `AUTOGLM_API_KEY` | 可选 | — | AutoGLM API Key。不设置时基础浏览器/App工具仍可用 |
| `AUTOGLM_BASE_URL` | 可选 | `https://open.bigmodel.cn/api/paas/v4` | AutoGLM API 地址 |
| `AUTOGLM_MODEL` | 可选 | `autoglm-phone` | 视觉模型名称 |
| `AUTOGLM_MAX_STEPS` | 可选 | 30 | 最大执行步数 |
| `AUTOGLM_USE_PLAYWRIGHT` | 可选 | true | 是否启用 Playwright 浏览器控制 |
| `AUTOGLM_SCREENSHOT_DIR` | 可选 | `~/.carpai/screenshots` | 截图保存目录 |
| `AUTOGLM_BASELINE_DIR` | 可选 | `~/.carpai/regression_baseline` | 回归测试基线截图目录 |

## 提供的工具

### Web 浏览器工具（需 Playwright）

| 工具 | 说明 |
|------|------|
| `browser_navigate(url)` | 导航到 URL |
| `browser_click(selector, text)` | 点击元素（CSS选择器或文本）|
| `browser_type(selector, text)` | 输入文本 |
| `browser_screenshot(description)` | 截图（返回 base64）|
| `browser_extract(selector)` | 提取页面文本 |
| `browser_info()` | 获取页面信息 |
| `browser_close()` | 关闭浏览器 |

### 移动 App 工具（需 ADB）

| 工具 | 说明 |
|------|------|
| `app_launch(package, activity)` | 启动应用 |
| `app_tap(x, y)` | 点击坐标 |
| `app_type(text)` | 输入文本 |
| `app_swipe(x1,y1,x2,y2)` | 滑动 |
| `app_back()` | 返回 |
| `screen_snapshot(description)` | 截取设备屏幕 |

### 智能自动化工具

| 工具 | 说明 |
|------|------|
| `auto_plan(instruction, platform)` | 自然语言描述任务，自动规划执行 |
| `regression_run(test_suite, baseline_dir, diff_threshold)` | 回归测试：执行步骤→截图→与 baseline 比对→输出报告 |

## 回归测试示例

```json
// 测试用例文件: test_suites/login_flow.json
[
    {"action": "navigate", "url": "https://app.carpai.dev/login", "screenshot_after": true},
    {"action": "type", "selector": "#email", "text": "test@carpai.dev"},
    {"action": "type", "selector": "#password", "text": "test123"},
    {"action": "click", "selector": "button[type='submit']"},
    {"action": "wait", "seconds": 3, "screenshot_after": true},
    {"action": "screenshot", "description": "dashboard_overview"},
    {"action": "assert_text", "text": "Welcome"}
]
```

调用:
```
carpai mcp call open_autoglm regression_run '{
    "test_suite": "test_suites/login_flow.json",
    "diff_threshold": 5.0
}'
```

## 与 CarpAI 的集成

无缝集成，无需修改 CarpAI 核心代码：

```yaml
# config/mcp_servers.yaml 已添加:
open_autoglm:
  command: python
  args: ["mcp-servers/open_autoglm/src/server.py"]
  env:
    AUTOGLM_API_KEY: ${AUTOGLM_API_KEY}
    AUTOGLM_SCREENSHOT_DIR: ${CARPAI_DATA_DIR:-~/.carpai}/screenshots
  enabled: true
```

**CarpAI Agent 中自然语言调用**:
```
用户: "帮我打开浏览器，登录到admin后台截图发给我"
CarpAI Agent → MCP Client → open_autoglm server(Playwright)
                            → 截图返回 → Agent 分析
```
