# emacs-ui 设计文档索引

`emacs-ui/` 是 jcode 的 Emacs 前端：用 Emacs Lisp 实现一个与 `jcode-tui` **语义一致**的对话界面，通过 jcode 的稳定 harness API v1 与 daemon 通信，不修改任何 Rust 代码。

| 文档 | 内容 |
| --- | --- |
| [ARCHITECTURE.md](./ARCHITECTURE.md) | 目标/非目标、系统上下文、组件划分、数据流、非功能需求、兼容性 |
| [PARITY.md](./PARITY.md) | 与 jcode-tui 的功能对齐矩阵（P0/P1/P2）与验收口径 |
| [EVENT-MAPPING.md](./EVENT-MAPPING.md) | `ApiEvent` → Emacs UI 元素的映射、顺序与幂等规则 |
| [DECISIONS.md](./DECISIONS.md) | ADR 索引与待决事项 |
| [IMPLEMENTATION_PLAN.md](./IMPLEMENTATION_PLAN.md) | `emacs-ui/` 目录结构、里程碑、DoD、任务拆分、测试策略 |
| [adr/](./adr/) | 单篇架构决策记录（Context / Decision / Alternatives / Consequences） |

## 一句话结论

采用 `jcode api-bridge --stdio` 承载 harness API v1（NDJSON）；Emacs 侧用 `special-mode` 派生 `jcode-chat-mode`，以 text properties + overlays + markers 做增量渲染，单线程 filter 分帧 + 50ms 合帧；一 session 一连接一 buffer；零第三方依赖，Emacs ≥ 27.1；工具审批因 API 能力缺失在 v1 明确不支持。

## 阅读顺序

1. 先读 `ARCHITECTURE.md` §1–§4（为什么这样做）。
2. 再看 `PARITY.md`（做到什么程度算“与 TUI 一致”）。
3. 实现时对照 `EVENT-MAPPING.md` 与 `IMPLEMENTATION_PLAN.md`。
4. 变更设计时先改 ADR，再改实现。
