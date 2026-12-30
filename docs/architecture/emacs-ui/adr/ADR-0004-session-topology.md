# ADR-0004：会话拓扑与 buffer 生命周期

- Status: Accepted
- Date: 2026-12-27
- Amended: ADR-0008（单会话模型替换多会话并存部分，2026-12-30）
- Related: ARCHITECTURE.md §4.3、§4.4.3；PARITY.md §4

## Context

harness API 的连接语义：

- `hello` 之后可以 `list_sessions`；
- `attach_session {session_id}` 表示“attach 并订阅该 session 的事件流”，`detach_session` 解绑；
- 带 `session_id` 的事件按 session 路由；`hello_ok`、`ok`、`error`、`sessions`、`attached`、`session_forked`、`pong`、`soft_interrupts_cancelled`、`background_tool_result`、`credential_updated`、`unknown` 等全局/回复类事件没有 `session_id`，按 `reply_to` 或从 `attached.session.session_id` 处理；
- 一个 `--stdio` bridge 进程只服务一个 API 连接。

Emacs 侧需要决定：

1. 一个连接 attach 多个 session，还是每个 session 一个连接？
2. 一个 session 一个 buffer，还是复用 buffer？
3. `kill-buffer` 时是否结束 daemon session？
4. 同一 session 被两个 Emacs frame/buffer 打开时怎么办？

## Decision

1. **一 session 一连接一 buffer**：每个 `jcode-emacs--session` 持有自己的 bridge 子进程与转录 buffer；buffer 名 `*jcode: <display-title>*`。
2. **连接在首次 attach 时懒创建**：打开既有 session 或新建 session 时才启动 bridge，避免 Emacs 启动即拉起 daemon。
3. **`kill-buffer` = detach + 结束子进程**，不删除/归档 daemon session；归档必须显式 `jcode-emacs-archive-session`。若 session 由本客户端 `create_session` 创建且用户配置 `jcode-emacs-archive-on-kill`，才发 `archive_session`（默认关闭）。
4. **同一 session 重复打开**：若已有 buffer，`jcode-emacs-open-session` 直接切换过去（`get-buffer` 按 `session-id` 查找），不新建连接。
5. **session picker 是唯一入口**：`jcode-emacs` = 有当前 buffer 则切回，否则 picker（最近使用优先，可 `C-u` 新建）。
6. **fork/transfer** 结果作为**新 session** 打开新 buffer；原 buffer 不切换。
7. 多个 Emacs 实例操作同一 session：daemon 侧允许多客户端 attach（`session_connections` capability 决定是否显示 “其他客户端已连接”）；本端通过 `peer_user_message` 感知他人输入。

## Alternatives

| 方案 | 优点 | 缺点 |
| --- | --- | --- |
| **一 session 一连接一 buffer（选中）** | 生命周期清晰；事件路由无需多路解复用；崩溃隔离 | 多 session 时进程数增加；启动延迟按需承担 |
| 单连接 + 动态 attach/detach | 进程少 | attach 切换会丢事件窗口；UI 与连接状态耦合；重连需重建全部 session |
| 单 buffer 多 session（切换内容） | buffer 少 | 破坏滚动/折叠状态；与 Emacs buffer 心智模型冲突 |
| kill-buffer 即 archive session | 清理干净 | 误删用户会话；与 TUI “关闭窗口不删会话”不一致 |

## Consequences

- 正面：一个 session 的故障（进程崩溃、畸形帧）不影响其它 session。
- 正面：buffer 生命周期与用户直觉一致（关闭窗口 ≠ 删除对话）。
- 负面：多 session 并行时子进程内存增长；需在 picker 与 header-line 显示连接状态。
- 负面：重连后需要 `attach + get_history` 重建；本设计以“清空重建 + 保留 window-start”处理（EVENT-MAPPING §7）。
