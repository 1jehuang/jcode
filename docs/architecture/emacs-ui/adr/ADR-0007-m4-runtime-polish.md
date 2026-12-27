# ADR-0007：M4 运行时打磨与一致性收口

- Status: Accepted
- Date: 2026-12-27
- Related: ADR-0004、ADR-0005；ARCHITECTURE.md §4.4.3、§6.2、§6.5；PARITY.md #25；EVENT-MAPPING.md §5

## Context

M1–M3 交付后评审与测试留下了一组异常路径与一致性问题：

- 共享单连接在 attach 第二个 session 后会让第一个 session 的 `send_message` 被 bridge 拒绝；
- socket 模式连接失败会停在 `connecting`，且入口仍检查 `jcode` 二进制；
- 断连后没有退避，`kill-buffer` 未解注册/停 process/取消全部 timer；
- `SessionInfo.display_title` 不存在、buffer 命名与 ADR-0004 不一致、`C-c j` 在 require 时覆盖全局键、header 把 `token_usage` 标成 turn、archive/restore/rename 键位与 PARITY #25 不一致。

## Decision

1. **per-session 连接**：每个 session 拥有独立连接；首个 attach 可复用未绑定的 bootstrap 连接，之后对已绑定连接执行 attach/create/fork 时会新建连接并完成 `hello` 后再发请求。`kill-buffer` 发送 `detach_session`、停止该 session 的连接/进程、取消 timer 并从注册表移除；仅当 `jcode-emacs-archive-on-kill` 非 nil 且 session 的 `created-by-client` 为真时先发 `archive_session`。`created-by-client` 只在成功的 `create_session` 回复中置位；`attach_session` 已有 session 绝不置位（fork/attach 的既有会话不会被误归档）。
2. **socket 模式**：`JCODE_API_SOCKET → JCODE_RUNTIME_DIR → XDG_RUNTIME_DIR → TMPDIR → temporary-file-directory`；socket 连接失败置 `disconnected` 并写可读 `last-error`；纯 socket 模式不解析 `jcode` 二进制，仅 `--stdio` 模式要求。
3. **有限退避重连**：断连后按 `jcode-emacs-reconnect-initial-delay`（默认 0.1s）× `backoff-factor`（2.0），上限 `jcode-emacs-reconnect-max-delay`（5s），最多 `jcode-emacs-reconnect-max-attempts`（5）次；重连次数通过连接状态访问器与状态字符串暴露；`hello_ok` 成功后清零。
4. **buffer 命名**：在 ADR-0004 的 `*jcode: <display-title>*` 基础上加入 session 短 id（前 8 字符）保证唯一性：`*jcode: <display-title> (<short-id>)*`；display title 仍由 `title` → `working_dir` → “未命名”计算，不读取不存在的 `SessionInfo.display_title`。
5. **keymap 礼仪**：`jcode-emacs-prefix`（默认 `C-c j`，可设为 nil 跳过）只安装到 `jcode-emacs-mode-map`、`jcode-chat-mode-map` 与 `jcode-emacs-input-mode-map`；不再修改 `global-map`。命令表内 `a`/`r`/`R` 对应 archive/restore/rename（对齐 PARITY #25），attach-image 改为 `v`。
6. **用量文案**：`token_usage` 标注为最近一次 provider 调用（`in X / out Y`），不再写作 `turn`；turn 汇总只来自历史 `response_stats`。
7. **错误前缀**：状态/入口错误消息统一去掉重复的 `jcode`/`error` 前缀，只保留一次 `jcode-emacs:` 前缀。

## Alternatives

| 方案 | 优点 | 缺点 / 否决理由 |
| --- | --- | --- |
| **改文档为单连接语义**（一个 Emacs 连接 attach 多个 session，遇 attach 冲突时提示用户重连） | 实现改动最小，进程数少 | 违背 harness API“一连接同一时刻只服务一个 attached session”的语义（ADR-0004）；切换 session 会丢事件窗口、需手动重连；M3 baseline 已复现发送被拒/本地气泡残留。**否决，改为 per-session 连接** |
| 无限立即重试（断连即重连，无延迟/次数上限） | 恢复快、实现简单 | bridge 不可用时会忙循环拉高 CPU/日志噪声；无法在 UI 暴露尝试进度。**否决，改为有限指数退避（0.1s ×2，上限 5s，最多 5 次）** |
| 保留 `C-c j` 全局绑定（require 时 `define-key global-map`） | 任何 buffer 都能用命令 | 覆盖用户已有全局键，违反 ADR-0005 keymap 礼仪与 Emacs `C-c <letter>` 保留给用户的约定。**否决，改为仅 `jcode-emacs-mode-map`/chat/input mode maps，`jcode-emacs-prefix` 可配/可关闭** |
| `kill-buffer` 只 `detach_session`（不清理进程/timer/registry） | 代码最少 | 残留进程、50ms flush/spinner/reconnect timer 与死 session 注册项，重复报错并泄漏资源；M2/M3 已暴露。**否决，改为 detach + 停进程 + 取消全部 timer + 反注册** |
| socket 失败保持 `connecting` 等用户手动重连 | 无需错误态 | 状态机永久挂起，命令静默失败；用户无法区分连接中与失败。**否决，改为落 `disconnected` + `last-error`** |

## Consequences

- 多个 session 各持一个 bridge 连接，进程数增加但故障隔离、与 ADR-0004 一致。
- socket 连接失败与 `kill-buffer` 不再遗留挂起状态、timer 或注册表项。
- 用户全局 `C-c j` 绑定不会被包加载覆盖；命令在 chat/input buffer 内通过 mode map 生效。
- 既有 M3 测试按新命名/文案/键位更新，测试总数由 52 增至 60+。
