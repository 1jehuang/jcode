# ApiEvent → Emacs UI 映射

来源：`crates/jcode-harness-api/src/events.rs`（`API_VERSION_MAJOR = 1`）。所有帧都是一行一个 JSON 对象，服务端帧形如：

```json
{"v":1,"reply_to":7,"ev":"attached","session":{...}}
{"v":1,"ev":"text_delta","session_id":"...","text":"Hel","message_id":"m1"}
```

客户端规则：

1. `reply_to` 存在 → 交给请求回调（`rpc`），**不**进 UI。
2. 否则按 `session_id` 路由到对应 session 的渲染器。
3. 未知 `ev` 或 `unknown` → 记日志、计数、跳过。
4. 所有 handler 必须可重入且幂等（重连后可能重复收到 `attached` / `history` / `todo_state` 快照）。

## 1. 握手与连接

第一帧必须是 hello（typed schema 里 `min_version`、`max_version`、`client` 必填，其它 opt-in 字段缺省为 false）：

```json
{"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,
 "client":"jcode-emacs/0.1.0","supports_tool_output_delta":true}
```

| 事件 | UI 效果 | 备注 |
| --- | --- | --- |
| `hello_ok {version,server,capabilities}` | 记录版本与 capability；header-line 显示 server 版本；按 capability 启用功能 | 第一帧必须是 `hello`；`version` 与请求的 `max_version` 不符则断开 |
| `ok`（带 `reply_to`） | 请求成功回调 | 对 `send_message` 只是“bridge 解析成功” |
| `error {code,message}` | 转录内错误行 / 回调查错 | `unsupported_version`、`unknown_session` 需给出可操作提示 |
| `pong` | 延迟显示（可选） | 用于连接健康检查 |
| `runtime_command_result {session_id,command,data,message}` | `jcode-emacs-info` 等运行时命令结果面板 | 带 `reply_to` 时走请求回调，否则按 session 展示 |
| `connection_phase {phase}` | header-line 阶段文本（connecting / sending request / waiting for response / streaming / retrying (n/m)） | 与 `session_status` 分离，不要合并成“loading” |

## 2. 会话与历史

| 事件 | UI 效果 | 备注 |
| --- | --- | --- |
| `sessions {sessions[]}` | 填充 session picker：`title`（为空时回退 `working_dir` 或“未命名”）、`working_dir`、`updated_at_ms`、`saved`、`archived`、`status` | `SessionInfo` 没有 `display_title` 字段，展示名由客户端计算；默认不列 archived；`transcript_bytes` 可用于排序/展示体量 |
| `attached {session}` | 绑定 buffer 与 session；设置 `default-directory`；更新 header-line | 一个连接一个 attached session |
| `session_forked {session}` | 打开新 buffer（fork 结果），原 buffer 保留 | |
| `history {session_id,messages[],images[]}` | 重建转录：`role` 决定 face；`tool` 重建工具卡片；`response_stats` 渲染 usage 卡；`images` 按 `history_message_index` / `anchor` 插入 | `role` 是 daemon 展示角色，不用 provider role |
| `session_recovery {continuation_message,reconnect_notice}` | 插入提示卡：`y` 发送 continuation / `n` 忽略 | 客户端决定是否续跑 |
| `session_status {status,pending_soft_interrupts?}` | header-line 状态；输入区可发送性 | 状态字符串保持原文，新增值只影响显示 |
| `session_renamed {title,display_title}` | buffer 名与 header-line 更新 | |
| `compacted {message}` | 提示“压缩已接受，稍后生效”，随后重新 `get_history` | 非同步语义 |
| `session_recovery` / `attached` 重复 | 幂等：不重复插入历史 | 以 `session_id` + message 计数去重 |

## 3. assistant 文本与 reasoning

| 事件 | UI 效果 | 备注 |
| --- | --- | --- |
| `text_delta {text,message_id?}` | 追加到当前流式块（合帧后写入） | 累积串保留，供 `text_replace` 使用 |
| `text_done {message_id?}` | 关闭当前流式块 | reasoning 单独结束不算文本边界 |
| `text_replace {text,message_id?}` | 用新文本整体替换该消息；空串撤回 | 可能在 `text_done` 之后 |
| `reasoning_delta {text}` | 追加到 reasoning 折叠块 | dim/italic |
| `reasoning_done {duration_secs?}` | 关闭 reasoning 块并显示耗时 | |

## 4. 工具调用

| 事件 | UI 效果 | 备注 |
| --- | --- | --- |
| `tool_start {call_id,name}` | 新建工具卡片（标题 + spinner） | 并行调用可能交错 |
| `tool_input_delta {call_id,delta}` | 追加参数区（等宽、未解析） | 不完整 JSON，不解析 |
| `tool_exec {call_id,name}` | 卡片状态 → running | |
| `tool_output_delta {call_id,delta}` | 追加输出区 | 仅在 hello opt-in `supports_tool_output_delta` 时；bridge 只把 >8 KiB 的**最终** `tool_done.output` 切块下发，不是实时工具输出流；最后一块之后的余量在 `tool_done.output` |
| `tool_done {call_id,name,output,error?}` | 卡片落定：成功/失败 face；输出合并；diff 高亮；超限折叠 | `output` 是 `tool_output_delta` 之后的剩余部分 |
| `tool_call {call_id,name,input}` | 客户端自定义工具调用：执行后回 `tool_result` | v1 不注册自定义工具，记录并返回错误说明 |
| `tools {tools[]}` | 缓存工具清单，供 `/tools` 展示 | |
| `side_pane_images {images[]}` | 在锚点插入图片 | 同 `RenderedImage` 安全限制 |
| `background_progress {task_id,label,percent?,summary,done}` | 头部/模式行进度；`*jcode-tasks*` 条目；`done` 后移除 | 与后台 bash 任务对应 |
| `background_tool_result {moved,tool_call_id?,tool_name?}` | 提示“已转入后台” | |
| `mcp_ready {tool_count,failed_servers[]}` | 启动提示（失败服务器列表） | |

## 5. 用量、模型、面板

| 事件 | UI 效果 | 备注 |
| --- | --- | --- |
| `token_usage {input,output,prompt_tokens?,cache_*,pricing?,effective_budget?}` | header-line：`ctx 12k/200k · in/out · 成本（若有）`（文案为 `in X / out Y`，不写作 turn） | 是“最近一次 provider 调用”，不是累计 |
| `context_cap_changed {max_context_tokens,effective_budget}` | 更新上下文百分比分母 | |
| `kv_cache_miss {message,harness_caused,...}` | 信息行；`harness_caused=true` 用 warning face | 不要吞掉 |
| `model_info {provider,model,reasoning_effort?,auth_method?,account_label?}` | header-line 模型段 | 也用于 `/model` 当前值 |
| `models {models[],current?}` | `completing-read` 候选 | |
| `runtime_info {...routes[]}` | `jcode-emacs-info` 详情 buffer | |
| `todo_state {state: TodoSnapshot}` | 更新 `*jcode-todos*`（整体替换），内联卡同 | `todos/plan/goals/gate_observations/running_*` |
| `side_panel_state {snapshot}` | 整体替换 `*jcode-side-panel*`；空 snapshot 关闭窗口 | |
| `applet_state {snapshot}` | 更新 applet 摘要区（v1 只读） | |
| `files` / `file_content` / `text_matches` / `file_status` | 供 `jcode-emacs-find-file` 等命令使用 | 非转录事件 |
| `credential_updated` | 提示凭据变化 | |

## 6. turn 结束与错误

| 事件 | UI 效果 | 备注 |
| --- | --- | --- |
| `turn_stopped {reason,message,provider_stop_reason?}` | 状态行（warning/error face），不进 assistant 文本 | 异常停止，总是先于 `turn_done` |
| `turn_done {success?,stop_reason?,pending_soft_interrupts?}` | 关闭 turn：停止 spinner、恢复输入、更新耗时；`success=false` 显示错误状态 | 旧 bridge 无 `success` 时按 `turn_stopped`/`error` 判断，**不得**假定成功 |
| `message_accepted` | 最早未确认的用户气泡 → 正式 | 事件不带内容，按 FIFO |
| `peer_user_message {content}` | 插入“其他客户端输入”的用户气泡 | 不计入本端发送队列 |
| `soft_interrupt_injected {content?,client_ids[],point,tools_skipped?,display_role?}` | 把本地 pending 气泡转为已投递；`display_role` 决定 system/background 样式 | 以 `client_ids` 匹配，不要比文本 |
| `soft_interrupts_cancelled {cancelled[],not_queued[]}` | 清理对应 pending 气泡 | |
| `permission_request` | **v1 不会出现**（无 `permissions` capability）；若出现则插入提示并回 `deny` 说明 | 见 ADR-0006 |
| `wake_requested {reason,notification}` | 提示用户何时继续 | 仅外部唤醒模式 |

## 7. 渲染顺序与幂等

1. `attached` 与 `side_panel_state` / `applet_state` / `session_recovery` 可能先于 `attached` 到达 → 按 `session_id` 建临时 session 状态，等 `attached` 再绑定 buffer。
2. `history` 可能重复（重连）→ 清空重建，但保留滚动位置（保存 `window-start`）。
3. `todo_state` / `side_panel_state` / `applet_state` 是**整体快照**，必须替换而非合并。
4. `token_usage` 是单次调用；`response_stats`（历史）是整轮汇总；不要混用。
5. 任何 handler 抛错 → `condition-case` 捕获、写入 `*jcode-emacs-log*`、继续消费后续帧（一个坏帧不能拖垮会话）。
