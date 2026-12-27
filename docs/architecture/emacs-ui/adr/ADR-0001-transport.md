# ADR-0001：传输方式选择

- Status: Accepted
- Date: 2026-12-27
- Deciders: architecture-design
- Related: ARCHITECTURE.md §3、§4.4；PARITY.md §1

## Context

Emacs 需要一个与 daemon 通信的通道。仓库中存在多种可用入口：

1. 稳定 harness API v1（`crates/jcode-harness-api`），NDJSON，可由 `jcode api-bridge --stdio`（单连接 stdin/stdout）或 `jcode api-bridge --api-socket <path>`（Unix socket）提供；
2. 内部 legacy 协议（`jcode.sock`，`crates/jcode-protocol` 的 `Request`/`ServerEvent`），TUI 在用，但语义标注为内部、随版本变化；
3. ACP（`src/cli/acp.rs`），面向编辑器作为 agent client 的 JSON-RPC 协议（Zed 生态），请求/响应模型围绕“编辑/权限”，不是完整会话 UI；
4. 直接跑 `jcode` TUI 于 `vterm`/`term`，以终端字节流呈现。

约束：

- Emacs Lisp 无法内嵌 Rust，只能子进程或 socket；
- `make-process` 支持 UTF-8 管道，`make-network-process :family 'local` 支持 Unix socket（Emacs 26+）；
- 用户可能未启动 daemon，客户端必须能自行拉起；
- Windows 上 `api-bridge` 不可用（`cfg(unix)`）。

## Decision

**主传输：`jcode api-bridge --stdio` 子进程，NDJSON harness API v1。**
**可选传输：连接已存在的 API socket，用于多客户端共享同一个 bridge。** 路径解析以 `jcode_harness_api::api_socket_path()` / `runtime_dir()` 为唯一真相（`crates/jcode-harness-api/src/sockets.rs`）：`JCODE_API_SOCKET` → `JCODE_RUNTIME_DIR` → `XDG_RUNTIME_DIR` → macOS `TMPDIR` → 临时目录 fallback，文件名为 `jcode-api.sock`。注：`crates/jcode-harness-api-server/src/lib.rs` 顶部 doc comment 里的 `~/.jcode` 已过时，以该函数为准。

- 一个 Emacs session buffer 对应一个 bridge 子进程（见 ADR-0004）；
- `--stdio` 自动拉起 daemon（"Starts the shared daemon if needed"），避免用户手工启动；
- 不启用 `--cleanup-on-eof`，除非该 session 由本 Emacs 创建且用户明确要求（默认 detach，不归档，防止误删用户会话）；
- 不使用 legacy 协议、不使用 ACP、不使用 vterm。

## Alternatives

| 方案 | 优点 | 缺点 | 结论 |
| --- | --- | --- | --- |
| **api-bridge --stdio（选中）** | 稳定版本化 API；自动启动 daemon；进程生命周期 = buffer 生命周期；无需 socket 路径探测与权限处理；错误/退出码可见 | 每 session 一个子进程（内存/启动开销）；无跨客户端事件复用 | 采用 |
| api socket | 多 Emacs/多客户端共享一个 bridge；连接快 | 需处理 socket 缺失/陈旧的启动竞态、权限、清理；仍需 bridge 常驻 | 作为可选 `jcode-emacs-transport='socket` |
| legacy 协议直连 | 与 TUI 完全同源；功能最全（含权限提示） | 无版本契约，随时破坏；解析 1000+ 行内部类型；维护成本高 | 拒绝 |
| ACP | 与编辑器生态一致；有标准权限流 | 面向“agent 改文件”的会话模型，不暴露转录/todo/usage/side panel；需另行拼装 UI 数据 | 拒绝（未来可做第二适配器） |
| vterm 跑 TUI | 视觉最接近；零协议工作 | 不是 Emacs 原生界面；无法 isearch/复制/折叠；依赖 vterm 模块；无法做 face 定制；与“Elisp 插件”目标不符 | 拒绝 |

## Consequences

- 正面：协议稳定、实现量最小、无需改动 Rust；bridge 已由 Rust/TS SDK 验证。
- 负面：每 session 一个 bridge（~几十 MB RSS 量级）；bridge 启动/握手有 100~400ms 延迟（可按需懒启动并在 header-line 显示 connecting）。
- 负面：**API 路径不提供权限提示**（见 ADR-0006），Emacs 端工具执行是 unattended 的。
- 负面：Windows 不支持，需在 README 与 `jcode-emacs--check-platform` 中明确。
- 兼容：bridge 版本升级时只需处理 `hello_ok.version` 与 capability 列表，不解析内部协议。
