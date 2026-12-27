# ADR-0006：权限与确认交互

- Status: Accepted
- Date: 2026-12-27
- Related: ARCHITECTURE.md §3、§6.3、§7；PARITY.md §7

## Context

jcode-tui 支持工具调用审批：daemon 发 `permission_request`，TUI 弹确认，客户端回 `permission_response {allow|allow_always|deny}`。

但经 harness API 路径：

- bridge 的 `hello_ok.capabilities` **不包含** `permissions`；
- bridge 源码注释明确：“The legacy protocol does not surface permission prompts on this path, so the bridge never emits `permission_request`”；
- 收到 `permission_response` 会返回 “this server does not issue permission prompts (no `permissions` capability), so there is nothing to respond to”。

也就是说：**任何 API 客户端（含 Rust/TS SDK、桌面、以及本 Emacs 插件）当前都无法参与工具审批**，工具在 daemon 侧按既有权限策略执行。TUI 经 legacy 协议可以接收 `permission_request`（`crates/jcode-tui-permissions`），差异仅在于 API 路径不暴露审批能力。

Emacs 侧仍然存在需要“确认”的交互：关闭有运行中 turn 的 buffer、归档会话、rewind、发送大图片、重连后是否续跑（`session_recovery`）。

## Decision

1. **不实现工具权限审批 UI**，并在 README、`jcode-emacs` 启动 banner、`jcode-emacs-help` 中明确说明“工具调用不经 Emacs 确认”。这是 v1 的显式限制，不是遗漏。
2. **协议上仍然兼容**：若未来 `hello_ok` 出现 `permissions` capability，客户端自动启用审批队列（handler 已实现，见下）；当前不会触发。
3. **客户端侧确认**走统一队列 + timer（不在 filter 内）：
   - `jcode-emacs-confirm-actions`（默认 `ask`）：关闭运行中 buffer、archive、rewind、清除历史；
   - 交互用 `read-char-choice`（短确认）或 `completing-read`（多选项），并在转录中记录一条 system 行（可追溯）；
   - `session_recovery` 用 `y/n` 提示，默认 `n`（不自动续跑，避免意外消耗 token）。
4. **策略可配置**：`jcode-emacs-confirm-policy` = `ask` / `never`（批处理/测试场景）；`allow` 不提供（不能伪造不存在的权限能力）。
5. 若收到 `permission_request`（例如未来 bridge 启用）：入队，弹出 `Allow / Allow always / Deny`，用 `permission_response` 回复；`request_id` 去重，超时（默认 5 分钟）自动 `deny` 并记录。

## Alternatives

| 方案 | 优点 | 缺点 |
| --- | --- | --- |
| **不实现审批 + 明确文档（选中）** | 与 API 现实一致；不写死代码；不误导用户 | 与 TUI 行为存在能力差异 |
| 走 legacy 协议以获取审批 | 功能最全 | 破坏版本契约、维护成本高（见 ADR-0001） |
| 在 Emacs 侧用 `before-save-hook` 等做“软审批” | 看起来有控制 | 工具在 daemon 执行，Emacs 无法拦截；属于假安全 |
| 等 Rust 侧新增 `permissions` capability | 干净 | 超出本设计范围；需要另开任务 |

## Consequences

- 正面：不会给用户“我能批准工具”的错觉；实现与协议能力一致。
- 负面：与 TUI 存在一处明确的能力差异，必须在 `PARITY.md` 与 README 中持续记录。
- 后续：若产品需要 Emacs 端审批，应新增一个 Rust/服务端任务，为 harness API 增加 `permissions` capability 与事件，再在本插件启用（接口已在设计中预留）。
