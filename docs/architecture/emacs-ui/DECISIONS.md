# 架构决策索引（emacs-ui）

| ADR | 标题 | 状态 | 关键结论 |
| --- | --- | --- | --- |
| [ADR-0001](./adr/ADR-0001-transport.md) | 传输方式 | Accepted | `jcode api-bridge --stdio` + harness API v1；socket 模式可选 |
| [ADR-0002](./adr/ADR-0002-rendering-model.md) | 渲染模型 | Accepted | `special-mode` + text properties/overlays + markers；不用 org/widget/comint |
| [ADR-0003](./adr/ADR-0003-event-loop.md) | 并发与事件循环 | Accepted | 单线程 filter 分帧 + 0.05s 合帧 timer；交互不在 filter 内 |
| [ADR-0004](./adr/ADR-0004-session-topology.md) | 会话拓扑 | Accepted | 一 session 一连接一 buffer；kill-buffer = detach |
| [ADR-0005](./adr/ADR-0005-packaging-and-deps.md) | 依赖与打包 | Accepted | 零第三方依赖；Emacs ≥ 27.1；`C-c j` 前缀 |
| [ADR-0006](./adr/ADR-0006-permissions.md) | 权限与确认 | Accepted | 工具审批在 API 路径不可用；客户端确认队列 + 文档明确 |
| [ADR-0007](./adr/ADR-0007-m4-runtime-polish.md) | M4 运行时打磨与一致性收口 | Accepted | per-session 连接强制；socket 失败/有限退避重连；kill-buffer 全量清理；模式局部 `C-c j` 前缀；buffer 短 id 命名；`token_usage` 文案 |

## 待决事项（Open Questions）

1. **bridge `permissions` capability**：是否由服务端补齐？（需要单独 Rust 任务，不在本设计范围）
2. **bridge 进程常驻策略**：是否允许“一个 Emacs 一个共享 socket 连接”以减少进程数？（当前默认 stdio，一 session 一进程）
3. **图片渲染默认值**：`jcode-emacs-image-max-bytes` 默认 4 MiB 是否合适（受 `image-max-width` 影响）？
4. **Windows/WSL**：`api-bridge` 为 `cfg(unix)`；WSL 可用，原生 Windows 需服务端支持，文档标注不支持。

## 决策变更流程

- 任何改变“传输方式 / 渲染模型 / 会话拓扑 / 依赖”的改动必须新增 ADR（`Status: Superseded` 旧条目并在新 ADR 说明差异），不接受仅改实现。
- capability 相关行为必须由 `hello_ok.capabilities` 驱动；不得按 bridge 版本号硬编码分支。
