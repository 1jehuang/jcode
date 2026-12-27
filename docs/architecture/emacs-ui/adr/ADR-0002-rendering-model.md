# ADR-0002：转录渲染模型

- Status: Accepted
- Date: 2026-12-27
- Related: ARCHITECTURE.md §4.2、§6.1；PARITY.md §1–§2

## Context

对话转录是**持续增长、流式更新、包含多种块类型**的只读文档：用户消息、assistant 文本（逐 token 追加）、reasoning（可折叠）、工具卡片（头/参数/输出/diff，可折叠）、usage 卡片、系统状态行、图片。

候选渲染方案：

1. `special-mode` 派生 major mode + `text properties` + `overlay`（Emacs 原生文档模型）；
2. org-mode（结构化 headline/block）；
3. widget（`widget-create`，可交互组件树）；
4. comint（`comint-mode`，行式进程输出 + 输入区）；
5. 每次事件全量重建 buffer。

约束：

- 流式文本必须能 O(1) 追加、可整体替换（`text_replace`）；
- 用户必须能 isearch、复制、用 `outline`/`TAB` 折叠、用 `imenu` 跳转；
- 大量消息（1 万+）不能让每次事件触发全量 font-lock；
- 不引入重量级第三方依赖。

## Decision

采用 **`special-mode` 派生的 `jcode-chat-mode`**：

- 转录 buffer 只读（`inhibit-read-only` + `read-only` text property）；
- 块结构用 **text properties**（`jcode-emacs-block` 类型、`jcode-emacs-call-id`、`jcode-emacs-message-id`）+ **overlay**（折叠 `invisible`、spinner、当前流式块的高亮）；
- 流式文本用 **marker** 定位插入点，累积串保存在 session struct，`text_replace` 用累积区域整体替换；
- 折叠用自定义 `jcode-emacs-toggle-block`（overlay `invisible`），不依赖 `outline-minor-mode` 的 headline 语法（避免内容中的 `*` 干扰）；
- 交互按钮用 `button`（`insert-text-button`）实现“展开/复制/在项目中打开”，不使用 widget 树；
- Markdown 渲染是**可选增强**：`markdown-mode` 存在时对 assistant 消息做 `markdown-fontify-region` 式处理，否则内置轻量 face（标题/代码块/行内代码）——不把 `markdown-mode` 作为硬依赖。

## Alternatives

| 方案 | 优点 | 缺点 |
| --- | --- | --- |
| **special-mode + props/overlays（选中）** | 增量更新简单；isearch/复制/折叠/undo 原生；零依赖 | 需要自己管理 marker 与折叠状态 |
| org-mode | 折叠/跳转现成；导出方便 | 流式插入时结构解析开销大；内容中的 `*`、表格会误判；org 语法与聊天内容冲突 |
| widget | 组件化、事件绑定清晰 | 每次状态变化要重建 widget；流式追加不适用；性能差 |
| comint | 进程输出 + 输入区现成 | 行式模型不适合多行块/工具卡片；无法优雅处理 `text_replace` |
| 全量重建 | 实现最简单 | 破坏 point/scroll/undo；大数据量不可用 |

## Consequences

- 正面：渲染层可以只做“在 marker 处插入/替换”，性能可预测。
- 正面：用户可以像读普通文档一样 isearch、复制、保存（`write-region` 导出转录）。
- 负面：折叠/块边界需要自己维护；必须保证 marker 在 `kill-buffer` 时清理。
- 负面：图片/表格等富内容只能近似呈现（`insert-image`、等宽表格）。
