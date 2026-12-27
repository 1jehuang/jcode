# ADR-0003：并发与事件循环

- Status: Accepted
- Date: 2026-12-27
- Related: ARCHITECTURE.md §4.4.2、§6.1、§6.2；EVENT-MAPPING.md §7

## Context

`text_delta` 可能以每秒数千帧到达。Emacs 是单线程事件循环：

- process filter 在读取数据时同步执行，**不能阻塞**（阻塞会停止读取、丢失/延迟所有事件）；
- 每次 buffer 修改都会触发布局、font-lock、overlay 重算；逐帧插入会 O(n²)；
- 用户交互（`read-char-choice`、`y-or-n-p`）在 filter 中会重入事件循环，产生不可预期状态。

可选方案：

1. 单线程：filter 只做分帧/解析，UI 变更由 timer 合帧；
2. 线程（`make-thread`）读 socket，主线程消费队列；
3. 异步子进程 + `accept-process-output` 轮询；
4. 每帧直接渲染（朴素实现）。

## Decision

**单线程 + 分帧 + 定时合帧**：

- process filter 只做：追加到字节缓冲 → 按 `\n` 切帧 → `json-parse-buffer`/`json-parse-string` → 入 **待处理队列**；不修改 buffer、不调用可能阻塞的函数。
- 一个 0.05s 的重复 timer（`jcode-emacs-stream-flush-interval`）在 Emacs 空闲时消费队列：
  - 合并同一 session 的连续 `text_delta` 为一次插入；
  - 逐条处理其它事件；
  - 每轮处理有上限（默认 500 帧或 5ms），避免长时间占用主线程。
- 非流式交互（权限确认/恢复提示/删除确认）**不在 filter 中**执行：入队后由 timer 弹出，用 `read-char-choice`/`completing-read` 交互；交互期间暂停该 session 的队列消费。
- 长历史渲染分批（`run-with-idle-timer`），每批 N 条消息。
- filter 内任何解析错误：记录原始行、计数、继续；连续 20 个错误帧才标记连接异常。

## Alternatives

| 方案 | 优点 | 缺点 |
| --- | --- | --- |
| **单线程 + timer（选中）** | 无锁；与 Emacs UI 天然一致；实现简单；可精确控制优先级 | 极端流量下可能积压（有上限与告警） |
| `make-thread` | 读取与渲染解耦 | Lisp 线程共享全局状态，UI 操作仍需主线程；调试复杂；收益有限 |
| `accept-process-output` 轮询 | 简单 | 需要手动调度，易忙等；仍阻塞主线程 |
| 直接逐帧渲染 | 代码最少 | 流式性能崩塌、font-lock 抖动、输入卡顿 |

## Consequences

- 正面：输入永不因流式输出而卡死；渲染吞吐可通过合帧参数调节。
- 正面：交互提示不会在 filter 中重入，状态可预测。
- 负面：文本显示有 ≤50ms 延迟（可配置到 16ms）；需要处理“队列积压”指标（header-line/日志）。
- 负面：`text_replace` 必须等合帧后才能应用，需在 session struct 中保留累积串与待应用替换。
