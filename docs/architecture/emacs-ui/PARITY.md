# 与 jcode-tui 的功能对齐矩阵

判定原则：**语义一致**（同一事件在两端表达同一事实），交互用 Emacs 原生方式表达。
优先级：**P0** = v1 验收必须；**P1** = v1 尽力，允许延后一个里程碑；**P2** = 不在 v1 范围。

## 1. 转录与流式

| # | jcode-tui 能力 | Emacs 等价实现 | 优先级 | 说明 |
| --- | --- | --- | --- | --- |
| 1 | 用户消息气泡（`› ` 前缀） | `jcode-emacs-user-face` + `› ` 前缀，只读 | P0 | 发送后先 queued，`message_accepted` 后转正式 |
| 2 | assistant 流式文本 | marker + 合帧写入，`jcode-emacs-assistant-face` | P0 | `text_delta` / `text_done` / `text_replace` 全支持 |
| 3 | reasoning（dim/italic，可折叠） | `jcode-emacs-reasoning-face` + 默认折叠 overlay | P0 | `reasoning_delta` / `reasoning_done` |
| 4 | system / error 状态行 | `jcode-emacs-system-face` / `jcode-emacs-error-face` | P0 | `turn_stopped`、`error`、MCP 失败等 |
| 5 | usage 卡片（每 turn 统计） | `History` 的 `response_stats` 渲染为可折叠卡片 | P1 | `token_usage` 走 header-line |
| 6 | background task 进度（进度条） | mode-line `%`/文本条 + `*jcode-tasks*` 列表 | P1 | `background_progress`，按 `task_id` 退休 |
| 7 | Markdown 渲染（标题/代码块/列表） | 原生 `markdown-mode`（可选）或内置轻量高亮 | P1 | 无 `markdown-mode` 时用 `prog-mode` 派生代码块 face |
| 8 | 图片（用户输入 / 工具结果） | `insert-image`（`image-mode`），按 anchor 插入 | P1 | 受 `jcode-emacs-image-max-bytes` 限制 |

## 2. 工具调用

| # | jcode-tui 能力 | Emacs 等价实现 | 优先级 | 说明 |
| --- | --- | --- | --- | --- |
| 9 | 工具卡片头（名称 + 运行状态） | `jcode-emacs-tool-face` 标题行 + spinner（`jcode-emacs--spinner` timer） | P0 | `tool_start` → `tool_exec` → `tool_done`；历史 `role="tool"` 复用同一卡片并默认折叠（call-id 取 `tool.id`，缺失用 `history-<index>`） |
| 10 | 参数增量展示 / 编辑类 inline diff 预览 | 编辑类工具从 input 解析 diff 行，`│ ` 前缀 + diff face；最多 `jcode-emacs-tool-preview-lines`（默认 12）行，超出取前/后一半并插 `… N 行已隐藏`；折叠态仍可见 | P0 | `tool_input_delta` 可能是不完整 JSON，**不要**边流边解析；输入只放 header 摘要，不渲染 `input:` / `output:` 字面标签；名单/口径对齐 TUI `is_edit_tool_name`（write/edit/multiedit/patch/apply_patch/replace） |
| 11 | 大工具输出分块下发 + 截断 | 合并 `tool_output_delta` 分块，超过 limit 折叠并提示行数 | P0 | 需 hello 显式 `supports_tool_output_delta: true`；bridge 只把 >8 KiB 的**最终**输出切块，并非实时 token 流 |
| 12 | diff 高亮（edit/write 类工具） | 检测 `output` 中的 unified diff，套 `diff-mode` face；编辑类 input 预览同样套 diff face | P0 | 非 diff 输出按普通等宽 |
| 13 | 并行工具调用互不串扰 | 以 `call_id` 为键的 buffer-local hash 管理卡片 | P0 | `tool_input_delta` 空 `call_id` 属 legacy，回落到最近一个 |
| 14 | 工具输出跳转（文件/行） | `button` + `xref`/`compilation-mode` 正则 | P2 | v1 只提供文本 |

## 3. 输入与 turn 控制

| # | jcode-tui 能力 | Emacs 等价实现 | 优先级 | 说明 |
| --- | --- | --- | --- | --- |
| 15 | 多行输入（Shift+Enter 换行） | 独立 `jcode-input-mode` buffer：`RET` 发送、`M-RET`/`C-j` 换行 | P0 | 避免在转录 buffer 内插入输入点 |
| 16 | 取消当前 turn | `jcode-emacs-cancel`（`C-c j k`）→ `cancel` | P0 | 状态以 `turn_done.success=false` 收尾 |
| 17 | 软打断（不取消，排队注入） | `jcode-emacs-soft-interrupt`（`C-c j i`） | P1 | 需要 `soft_interrupt_ids` capability 才显示排队数 |
| 18 | 队列消息状态 | input buffer mode-line 显示 pending 数 | P1 | `session_status.pending_soft_interrupts` |
| 19 | prompt 历史召回 | `comint-input-ring` 风格 ring | P1 | 本地持久化可选 |
| 20 | `!cmd` shell 直发 | `jcode-emacs-shell-command`（显式命令，不解析前缀） | P2 | API 无 `input_shell`；v1 不提供 |
| 21 | 附件图片粘贴/拖拽 | `jcode-emacs-attach-image`（`C-c j v`）读文件 → base64 | P1 | `send_message.images` |

## 4. 会话管理

| # | jcode-tui 能力 | Emacs 等价实现 | 优先级 | 说明 |
| --- | --- | --- | --- | --- |
| 22 | `/resume` 会话选择器 | `jcode-emacs-session-picker`（`completing-read` + 注释显示标题/目录/时间/saved） | P0 | `list_sessions` |
| 23 | 新建会话（可指定目录）/ 切换工作目录 | `jcode-emacs-new-session`（读 `default-directory`）、`C-c j d` `jcode-emacs-set-working-directory`（新目录创建新会话替换旧会话；input header-line/候选项显示 working_dir） | P0 | `create_session{working_dir}` |
| 24 | fork / transfer | `jcode-emacs-fork-session` / `-transfer-session` | P1 | `session_fork` capability |
| 25 | archive / restore / rename | `C-c j a` / `r` / `R`（`jcode-emacs-archive/restore/rename-session`；attach-image 为 `v`） | P1 | 对齐命令表（picker 用 `completing-read`，不单独建键位） |
| 26 | session recovery 续跑提示 | 转录内提示卡 + `y/n` 确认后 `send_message` | P1 | `session_recovery` |
| 27 | 标题自动更新 | transcript header-line + buffer 名更新 | P1 | `session_renamed` |
| 28 | 多窗口 workspace | 原生窗口/`tab-bar` + 每 Emacs 一个 session buffer（ADR-0008 单会话，切换会话替换当前） | P2 | 不实现 TUI workspace |

## 5. 面板与信息

| # | jcode-tui 能力 | Emacs 等价实现 | 优先级 | 说明 |
| --- | --- | --- | --- | --- |
| 29 | info widget（模型 / 上下文% / 成本 / git 分支） | input header 模型段 + transcript header ctx/usage（`jcode-emacs-header-line-format`）+ `jcode-emacs-info` 命令 | P0 | `model_info`、`token_usage`、`context_cap_changed`；header 拆分见 README |
| 30 | 状态栏 turn 阶段（connecting/streaming/...） | transcript header-line 状态段（input 的 mode-line 保留 `[ready]/[turn active] [pending N]`） | P0 | `connection_phase` + `session_status` |
| 31 | todo 卡片（alt+x 内联） | `*jcode-todos*` side window + `jcode-emacs-insert-todos` 内联卡 | P0 | `todo_state` |
| 32 | plan 展示 | todo 面板内 plan 段落 | P1 | `TodoSnapshot.plan` |
| 33 | side panel（alt+m，Markdown 页面） | `*jcode-side-panel*` buffer，Markdown 渲染 | P1 | `side_panel_state`，snapshot 整体替换 |
| 34 | applet（按钮/表单） | 文本摘要 + `button` 发送 `applet_action` | P2 | v1 只读；见 ARCHITECTURE §7 |
| 35 | swarm gallery / 面板 | 无 | P2 | 用 session picker 观察子会话 |
| 36 | 图表 / mermaid | 代码块原样显示 | P2 | 不做渲染 |
| 47 | treemacs 侧窗选中文件 | `jcode-emacs-side-window-treemacs-visit` 在弹窗中打开文件（不替换 transcript/input、不抢焦点）；目录保持 treemacs 原行为 | P2 | 可选 `treemacs` 集成，`with-eval-after-load` + `fboundp` 守卫；生效期间临时接管 `treemacs-mode-map` 的 `RET`/`TAB`/`<mouse-1>`，退出/换源恢复 |

## 6. 命令面

| # | jcode-tui 能力 | Emacs 等价实现 | 优先级 | 说明 |
| --- | --- | --- | --- | --- |
| 37 | `/help` `/commands` | `jcode-emacs-help`（`describe-mode` + 命令索引） | P0 | |
| 38 | `/model` `/models` | `jcode-emacs-select-model`（`completing-read`） | P0 | `list_models` / `set_model` |
| 39 | `/effort` `/fast` | `jcode-emacs-set-effort` / `-toggle-fast` | P1 | 需 capability 支撑，不支持时禁用并提示 |
| 40 | `/clear` `/cls` | `jcode-emacs-clear`（清空并 `clear`）/ `jcode-emacs-clear-view`（只清视图） | P0 | 二者语义必须区分 |
| 41 | `/rewind` | `jcode-emacs-rewind`（`completing-read` 选消息） | P1 | `rewind` / `rewind_undo` |
| 42 | `/compact` | `jcode-emacs-compact`，并在 `compacted` 后重取历史 | P1 | 异步语义，文案要说明“已接受、稍后生效” |
| 43 | `/git` `/commit` | 不内置；`jcode-emacs-shell-command` 在项目根跑 git | P2 | 避免与 `magit` 重复 |
| 44 | `/todos` | `jcode-emacs-todos` | P0 | |
| 45 | `/keys` `/colors` `/hotkeys` | 无 | P2 | Emacs 用 `describe-key` / `customize-face` |
| 46 | 斜杠命令输入补全 | input buffer `completion-at-point`（`capf`）索引等价命令 | P1 | 只补全 Emacs 侧命令 |

## 7. 已知不可对齐（v1）

| 差距 | 原因 | 用户可见后果 |
| --- | --- | --- |
| 工具调用权限确认 | API 路径不暴露权限提示（无 `permissions` capability） | 工具直接执行；README 必须提示 |
| 终端级复制/选择模式 | Emacs 原生 | 无影响 |
| 像素级配色 | face 体系不同 | 用语义 face，主题自适应 |
| TUI 的 workspace 多窗格 | 架构不同 | 用 Emacs 窗口/tab 表达 |
| 内嵌视频/图表 | 终端图像协议 | 只给文本或图片 |

## 8. 验收口径（v1）

v1 通过的最低集合 = 上表所有 **P0** 行：

1. 新建/恢复会话并渲染完整历史；
2. 发送 prompt，流式文本、reasoning、工具卡片（含 diff、截断、并行）正确呈现；
3. turn 结束状态（成功/异常/取消）与 header-line 状态一致；
4. todo 面板、模型信息、usage 显示；
5. 会话切换与 buffer 生命周期安全（不误杀 daemon session）。

会话一致性：本地 UI 采用单会话模型（ADR-0008）——新建/切换/fork/transfer
先关闭旧会话并停止其 api-bridge；kill 任一会话 buffer 或退出 Emacs 都停止
对应/全部活动连接，但不会归档或删除 daemon 侧 session。
