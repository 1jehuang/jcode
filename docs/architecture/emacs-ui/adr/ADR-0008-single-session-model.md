# ADR-0008：单会话模型与 api-bridge 进程生命周期

- Status: Accepted
- Date: 2026-12-30
- Related: ADR-0004、ADR-0007；ARCHITECTURE.md §4.4；PARITY.md #28

## Context

ADR-0004 与 ADR-0007 采用「一 session 一连接一 buffer」的 per-session
连接拓扑，但允许多个 session 同时留在同一个 Emacs 中。用户反馈了两类问题：

1. **退出残留**：`jcode-emacs--kill-emacs-cleanup` 只停止全局
   `jcode-emacs--connection`；`jcode-emacs-sessions--dedicated-connection`
   为会话创建的连接不在这个变量中，Emacs 退出时对应的
   `jcode api-bridge --stdio` 子进程无人停止。
2. **多会话并存**：`new-session` / `sessions-open` / `attach` / `fork` /
   `transfer` 都保留旧 transcript 与 input buffer，多个会话、多个进程同时
   存在，界面切换和资源清理都容易混乱。

同时，会话创建/切换时如果先保留旧会话、等异步 `attached` 回复再切换，
`M-x jcode-emacs` 的目录比较与新会话创建之间会出现重复建会话或旧目录
被静默复用的问题。

## Decision

1. **每 Emacs 只保留一个 jcode 会话**：任何进入新会话的动作
   （`M-x jcode-emacs`、`C-c j n` 新建、`C-c j s` 列表/恢复既有会话、
   fork/transfer、slash `/new` `/resume` `/fork`）先关闭当前会话，再建立
   新会话。关闭 = 发送 `detach_session`（按配置可 archive）+ 停止连接/进程 +
   取消 flush/spinner/reconnect timer + 从注册表移除 + kill transcript 与
   input buffer。
2. **一个会话一个连接一个进程**：`--dedicated-connection` 复用会话自身的
   活跃连接，否则新建连接并 `hello`；新建连接成功后把全局
   `jcode-emacs--connection` 指向该连接，避免全局 bootstrap 连接与会话
   专属连接各持一个 api-bridge 进程。连接记录在 `kill-emacs-hook` 中统一
   收集。
3. **退出与 buffer 生命周期**：
   - kill transcript buffer 或 kill input buffer 都会停止该会话连接、
     取消 timer、注销会话，并关闭另一侧 buffer；
   - `jcode-emacs--kill-emacs-cleanup` 收集所有活动连接（全局连接 +
     注册表中会话连接 + buffer-local 连接，去重），先清空各连接的
     status-callback 再 `transport-stop`，保持退出过程静默（不向
     minibuffer/batch 打印 `disconnected`）。
4. **入口行为**：`M-x jcode-emacs` 在目录与当前会话一致时只报告状态；
   目录不同时先关闭当前会话，再按新目录新建会话。session picker 仍用于
   切换既有会话，选中即替换当前会话。
5. **ADR-0004 的调整**：保留其「一 session 一连接一 buffer」的 per-session
   语义与 `kill-buffer` 不删除 daemon session 的原则；其中允许多个会话
   同时并存、fork/transfer 保留原 buffer 的部分由本 ADR 替换。

## Alternatives

| 方案 | 优点 | 缺点 / 否决理由 |
| --- | --- | --- |
| 保留多会话并存，仅修复退出时遍历所有连接 | 改动小，保留多窗口工作流 | 进程数与 buffer 数随使用增长，新/打开/attach 的清理路径分叉，用户明确反馈「多了会乱」；**否决** |
| 单连接 + 动态 attach/detach 多 session | 进程最少 | harness API 一连接同一时刻只服务一个 attached session，切换丢事件窗口；与 ADR-0004/0007 的 per-session 连接结论冲突；**否决** |
| 单会话但延迟到 `attached` 再关闭旧会话 | 新建请求仍可用旧连接发送 | 失败/重试期间两个会话与两个连接并存，重复 `M-x` 会重复建会话；**否决，改为入口处先关闭** |
| 单会话 + 关闭旧会话时同时 stop 全部连接 | 清理彻底 | 会误停无关连接且无法复用会话自身连接；**否决，改为按会话关闭并统一退出收集** |

## Consequences

- 正面：每个 Emacs 最多一个 transcript buffer、一个 input buffer、一个
  api-bridge 子进程；退出后不残留 bridge 进程。
- 正面：session 切换语义统一，`M-x`/picker/new/fork/transfer/slash 都走同一
  关闭旧会话路径；历史、折叠状态随旧 buffer 释放。
- 负面：切换会话会丢弃旧 transcript 的窗口/滚动状态（daemon 侧 session
  仍保留，可重新 attach 恢复历史）；fork/transfer 后原 buffer 不再保留，
  用户需在两次切换间查看结果。
- 正面：连接生命周期与 buffer 生命周期一致，测试可直接用
  `jcode-emacs-transport-stop` spy 与 buffer 计数验证。
