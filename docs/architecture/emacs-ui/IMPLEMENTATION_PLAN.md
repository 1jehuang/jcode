# 实施计划（emacs-ui）

本文件把设计拆成可交付的里程碑，供 coding 角色直接执行。每个里程碑都是独立可验证的切片；建议一卡一 MR。

## 0. 约束

- 只新增 `emacs-ui/` 目录；**不修改** 任何 Rust 代码、`Cargo.toml`、CI（如需 CI job，另开任务）。
- 每个里程碑的产物必须能在 `emacs -Q -batch` 下跑测试，不依赖真实 daemon。
- 真实 daemon 的集成验证只在 M4 做一次（人工/可选），其它里程碑用 NDJSON 夹具。
- 夹具来源：`docs/fixtures/bridge-v1/*.ndjson`（bridge v1 官方解码夹具）可复制进 `emacs-ui/test/fixtures/` 并补充本设计的事件样本。

## M0 骨架与协议层（P0）

**交付**

- `emacs-ui/jcode-emacs.el`：`defgroup`、版本、`jcode-emacs--check-platform`、autoload 声明、`jcode-emacs` 入口（未实现完整 UI 时给出明确 TODO 错误）。
- `emacs-ui/lisp/jcode-emacs-transport.el`：`make-process`（`jcode api-bridge --stdio`）与可选的 `make-network-process`（unix socket），UTF-8 管道，stderr → `*jcode-emacs-log*`。
- `emacs-ui/lisp/jcode-emacs-protocol.el`：`hello` 请求、`v` 校验、`reply_to` 关联、`ev` 解析、未知事件跳过、capability 集合。
- `emacs-ui/test/`：ER 测试骨架 + 夹具加载器（把 NDJSON 行喂给 filter，断言解析结果）。

**完成定义（DoD）**

1. `emacs -Q -batch -L . -L lisp -L test -l jcode-emacs-test-all -f ert-run-tests-batch-and-exit` 全绿；
2. 测试覆盖：分帧（半行/粘包/超大行）、`hello_ok` 解析、`reply_to` 回调、未知 `ev` 跳过、`v≠1` 拒绝；断言 hello 帧包含 `client` 与 `supports_tool_output_delta: true`；
3. `M-x jcode-emacs` 在无 `jcode` 可执行文件时给出可读错误，不抛 backtrace。

## M1 转录与流式渲染（P0）

**交付**

- `jcode-emacs-chat-mode.el`：只读 major mode、header-line、`imenu`（user/assistant 消息索引）、折叠命令。
- `jcode-emacs-render.el`：用户/assistant/system/error 块；`text_delta`/`text_done`/`text_replace`；reasoning 折叠块；`history` 全量重建（含 `tool` 行与 `response_stats`）。
- `jcode-emacs-input.el`：独立输入 buffer（`RET` 发送、`M-RET` 换行、草稿保留、发送历史 ring）。
- `jcode-emacs-session.el`：session struct、registry、turn 状态机（`session_status`/`connection_phase`/`turn_stopped`/`turn_done`）。
- 合帧 timer（50ms）与批量渲染上限。

**DoD**

1. 用夹具回放一段真实流式对话：文本、reasoning、turn 结束状态在 buffer 中与事件序列一致；
2. 发送消息后本地气泡先 pending、`message_accepted` 后转正式；`turn_done.success=false` 不产生 assistant 文本；
3. 1 万条 `history` 消息在 batch 测试中 < 2s 完成渲染；
4. 测试覆盖 `text_replace`（含空串撤回）、乱序 `message_id`、重复 `history`。

## M2 工具卡片与 turn 控制（P0）

**交付**

- `jcode-emacs-tools.el`：`tool_start`/`tool_input_delta`/`tool_exec`/`tool_output_delta`/`tool_done`；按 `call_id` 的卡片注册表；spinner；输出截断与折叠；diff 检测与 `diff-mode` face。
- 取消（`cancel`）、软打断（`soft_interrupt` + `client_id`）、`message_accepted`/`peer_user_message`/`soft_interrupt_injected` 的队列结算。
- 背景进度（`background_progress`）→ mode-line + `*jcode-tasks*`。

**DoD**

1. 并行工具调用（交错的 `tool_*` 事件）在 buffer 中生成两张互不串扰的卡片；
2. 工具输出 > `jcode-emacs-tool-output-limit` 时折叠且可展开；diff 输出使用 diff face；
3. `cancel` 后 turn 以 `success=false` 收尾，输入区恢复；软打断的 pending 数量与 `session_status.pending_soft_interrupts` 一致。

## M3 会话管理、面板与命令（P0/P1）

**交付**

- `jcode-emacs-sessions.el`：`list_sessions` picker（标题/目录/时间/saved）、create/attach/fork/archive/restore/rename、buffer 命名与重复打开去重、重连。
- `jcode-emacs-panels.el`：`todo_state` → `*jcode-todos*`；`side_panel_state` → `*jcode-side-panel*`；`token_usage`/`model_info`/`context_cap_changed` → header-line；`model_info` 与 `list_models`/`set_model`。
- `jcode-emacs-commands.el`：`C-c j` 前缀命令表、`jcode-emacs-help`、`clear`/`cls` 区分、`rewind`、`compact`、`attach-image`、`insert-todos`。

**DoD**

1. picker 能列出会话并打开；同一 session 重复打开复用 buffer；关闭 buffer 不影响 daemon 会话；
2. todo 面板随 `todo_state` 整体替换；side panel snapshot 为空时自动关闭窗口；
3. header-line 显示 `模型 · 状态 · ctx 使用率 · 最近 turn 用量`；
4. `clear` 与 `cls` 行为差异有测试（一个发 `clear`，一个只清 buffer）。

## M4 打磨、文档与一致性验收（P0/P1）

**交付**

- `emacs-ui/README.md`：安装（load-path/use-package/straight）、配置示例、与 TUI 的差异（尤其**无工具审批**）、故障排查。
- `Makefile`：`test`、`lint`（`checkdoc` + `package-lint`，后者可选）。
- `jcode-emacs-tui-keymap-mode`（可选）：TUI 常用动作映射。
- 性能与稳定性回归：大历史、长流式、进程崩溃、重连。
- `PARITY.md` 的 P0 条目逐条对照测试或人工核对记录。

**DoD**

1. 全新 Emacs（`-Q`）按 README 步骤可在 3 分钟内跑通：新建会话 → 发送 → 看到流式回复 → 看到工具卡片；
2. 断网/杀 bridge 进程后，buffer 显示 disconnected 且 `jcode-emacs-reconnect` 可恢复；
3. `checkdoc` 无 error；测试在 Emacs 27.1/28.2/29.4 至少各跑一次；
4. README 明确列出 Known Gaps（权限、applet、swarm、Windows）。

## 任务拆分建议（lead 派单用）

| 卡 | 主题 | requiredRole | 依赖 | 预估 |
| --- | --- | --- | --- | --- |
| T1 | M0 骨架与协议层 | coding | 无 | 1 天 |
| T2 | M1 转录与流式渲染 | coding | T1 | 1.5 天 |
| T3 | M2 工具卡片与 turn 控制 | coding | T2 | 1.5 天 |
| T4 | M3 会话管理、面板与命令 | coding | T2 | 1.5 天 |
| T5 | M4 打磨、文档与一致性验收 | coding | T3,T4 | 1 天 |
| T6 | 代码评审（各 MR 的 in-review 阶段） | code-review | 每卡 | — |
| T7 | 测试门禁 | testing | T1..T5 | 0.5 天 |

> 任务卡必须内联“交付物/验收标准/关键上下文”，不能只引用本文件路径。

## 测试策略

| 层 | 方式 | 覆盖 |
| --- | --- | --- |
| codec/RPC | 纯 ERT，直接调用 filter | 分帧、畸形帧、`reply_to`、版本 |
| 渲染 | ERT + `with-temp-buffer` 快照断言（`buffer-string` + props） | 各事件到文本/face |
| 状态机 | ERT，构造 session + 事件序列 | turn、工具、会话生命周期 |
| 集成 | `emacs -Q -batch` 启动真实 `jcode api-bridge --stdio`（环境变量开关） | 握手→建会话→发送→turn_done |

不使用 mock 网络；夹具就是真实 bridge 输出格式（`docs/fixtures/bridge-v1`）。
