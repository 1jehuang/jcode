# emacs-ui：jcode 的 Emacs 对话前端（架构设计）

- Status: Accepted（评审通过，等待人工合并 MR #5；Kaneo 任务 #1）
- Owners: architecture-design（AD01）
- Scope: 新增 `emacs-ui/` 目录；**不修改** 任何现有 Rust 代码
- Related: [PARITY.md](./PARITY.md) · [EVENT-MAPPING.md](./EVENT-MAPPING.md) · [DECISIONS.md](./DECISIONS.md) · [IMPLEMENTATION_PLAN.md](./IMPLEMENTATION_PLAN.md)

## 1. 目标与非目标

### 1.1 目标

用户在 Emacs 中 `(require 'jcode-emacs)` 后，可以：

1. 新建或恢复一个 jcode session，并得到一个专属的对话 buffer；
2. 输入 prompt 发送给 agent，实时看到流式输出（文本、reasoning、工具调用、工具输出）；
3. 看到与 `jcode-tui` 语义一致的会话状态：turn 生命周期、工具卡片、模型信息、token usage、todo/plan、side panel、会话标题；
4. 执行取消（`cancel`）、软打断（`soft_interrupt`）、clear、rewind、fork、archive/restore、模型切换等操作；
5. 在不离开 Emacs 的情况下浏览、切换、创建多个 session；
6. 使用 Emacs 原生的复制、搜索、折叠、跳转、face 定制能力阅读对话。

“与 jcode-tui 一致”的判定标准是**信息与状态机一致**，而不是字形或像素一致：同一事件在 TUI 上以什么语义呈现，在 Emacs 上也必须以同一语义呈现（见 `PARITY.md` 的对齐矩阵）。

### 1.2 非目标（v1 明确不做）

| 非目标 | 原因 |
| --- | --- |
| 与 TUI 像素级/字形级一致 | Emacs 是文本编辑器，face、行宽、折行、滚动模型不同 |
| 内嵌终端跑 TUI（vterm） | 不是 Emacs 原生界面，无法复制/检索/折叠，且需要外部模块（见 ADR-0001） |
| 语音输入、swarm gallery、video export、mermaid 实时渲染 | TUI 专属或依赖终端/图形能力，v1 用文本 fallback |
| 富 applet 交互（表单、滑块、HTML） | API 只给 snapshot，v1 渲染文本摘要 + 简单按钮（见 §7） |
| 多 session 同屏 workspace | TUI 的 workspace 属于另一个 client 架构（`docs/MULTI_SESSION_CLIENT_ARCHITECTURE.md`），Emacs 用“一 session 一 buffer + 窗口管理”表达 |
| 修改 Rust 代码或新增 RPC | 本设计只消费已发布的 harness API |

## 2. 系统上下文

```mermaid
flowchart LR
  subgraph Emacs["Emacs 进程"]
    UI["jcode-emacs<br/>chat-mode / input / panels"]
    T["transport<br/>NDJSON v1"]
    UI <--> T
  end
  subgraph Bridge["jcode api-bridge --stdio (子进程)"]
    B["harness API v1<br/>↔ legacy 协议翻译"]
  end
  subgraph Daemon["jcode daemon"]
    S["sessions / 历史 / turn 状态"]
    P["provider 流式输出"]
    TL["tool 执行 / MCP"]
    S <--> P
    S <--> TL
  end
  T -- "stdin/stdout 每行一个 JSON 帧" --> B
  B -- "Unix socket: jcode.sock（legacy JSON）" --> Daemon
```

边界与所有权：

- **Emacs 只拥有 UI 状态**：buffer 内容、face、折叠、光标、输入草稿、窗口布局。
- **daemon 拥有会话真相**：转录历史、turn 状态、模型、工具执行、todo、side panel、applet snapshot。Emacs 不缓存“可写的真相”，只缓存渲染快照（`History`、`TodoState` 等）。
- **bridge 是协议适配层**：把稳定 API v1 翻译成内部 legacy 协议。Emacs 不得直接讲 legacy 协议（不稳定）。
- Emacs 不直连数据库、不读写 daemon 的 session 文件。

## 3. 关键约束（代码调研结论）

以下事实来自本仓库代码，是设计的前提：

1. **稳定 API 已存在**：`crates/jcode-harness-api` 定义 `API_VERSION_MAJOR = 1`、`API_VERSION_MINOR = 17`，并声明“Every frame is one JSON object on one line (NDJSON)”“clients must ignore unknown fields and skip unknown event kinds”。
2. **帧格式**：
   - 客户端 → 服务端：`ClientFrame { v, id, req, ... }`，`req` 为 tag（内部 tag 字段 `req`）。
   - 服务端 → 客户端：`ServerFrame { v, reply_to?, ev, ... }`，`ev` 为 tag；流式事件的 `reply_to` 省略。
3. **请求面**：`ApiRequest` 48 个变体，包含 `hello`、`list_sessions`、`create_session`、`attach_session`、`fork_session`、`transfer_session`、`detach_session`、`send_message`、`cancel`、`soft_interrupt`、`get_history`、`clear`、`rewind`、`list_models`、`set_model`、`get_todo_state`、`side_panel`/applet 相关、`archive_session`、`restore_session`、`rename_session`、`compact`、`ping` 等。
4. **事件面**：`ApiEvent` 53 个变体（`text_delta`、`text_done`、`text_replace`、`reasoning_delta`、`tool_start`、`tool_input_delta`、`tool_exec`、`tool_output_delta`、`tool_done`、`permission_request`、`session_status`、`connection_phase`、`token_usage`、`todo_state`、`side_panel_state`、`applet_state`、`turn_stopped`、`turn_done`、`history`、`attached`、`sessions`、`model_info`、`session_recovery`、`unknown` 等）。
5. **连接 = 一个 attached session**：`attach_session` 的语义是“attach 并订阅该 session 的事件流”，`detach_session` 显式解绑。因此一个连接同一时刻只服务一个 session（ADR-0004）。
6. **权限提示在该路径不可用**：bridge 代码明确说明 legacy 协议不在该路径暴露权限提示，`hello_ok.capabilities` 不含 `permissions`，收到 `permission_response` 会返回 “this server does not issue permission prompts”。**v1 的 Emacs 客户端无法交互式批准工具调用**（见 §7 与 ADR-0006）。
7. **能力协商**：`hello_ok.capabilities` 目前包含 `sessions`、`streaming`、`text_framing`、`tool_output_delta`、`turn_stop_reasons`、`turn_outcome`、`side_panel`、`persisted_session_discovery`、`runtime_info`、`usage_invalidation`、`named_token_usage`、`session_archive`、`session_retention`、`session_files`、`session_fork`、`todo_state`，并按 daemon 能力追加 `session_connections`、`runtime_commands`、`session_tools`、`soft_interrupt_ids`、`background_tool_result`、`mcp_ready` 等。客户端必须按 capability 决定是否启用功能，而不是按版本号猜测。**注意**：`tool_output_delta` 虽无条件出现在 capability 列表中，但 bridge 只在 hello 请求带 `supports_tool_output_delta: true` 时，才把 **>8 KiB 的最终工具输出**切块下发（`translate.rs` 的 `tool_done` 分支），因此客户端必须在 hello 中显式 opt-in（见 `EVENT-MAPPING.md` §1）。
8. **进程/套接字**：
   - `jcode api-bridge --stdio` 提供单连接 stdin/stdout 服务，必要时自动拉起共享 daemon，不创建 API socket；`--cleanup-on-eof` 可在 EOF 时取消并归档“由该 bridge 创建的” session。
   - `jcode api-bridge --api-socket <path>` 监听 `JCODE_API_SOCKET` / `$JCODE_RUNTIME_DIR|$XDG_RUNTIME_DIR/jcode-api.sock`。
   - 本仓库已有 Rust SDK（`crates/jcode-sdk`）与 TypeScript SDK（`sdk/typescript`）作为参考实现；Emacs 客户端在协议层与它们等价，不需要新的服务端支持。
9. **TUI 的功能面**：`crates/jcode-tui*` 负责转录渲染、工具卡片、todo 卡片、info widget（模型/用量/上下文）、session picker、side panel、applet、swarm、slash commands（`crates/jcode-protocol/src/builtin_commands.rs`）。Emacs 前端按 `PARITY.md` 分级对齐。

## 4. 架构

### 4.1 组件划分

```mermaid
flowchart TB
  subgraph L1["协议层"]
    C["codec<br/>分帧 / JSON 解析 / v-prefix 校验"]
    TR["transport<br/>process filter | network-process"]
    RPC["rpc<br/>id 分配 / reply_to 关联 / 超时"]
  end
  subgraph L2["状态层"]
    REG["session registry<br/>session_id → session struct"]
    ST["session state<br/>status / turn / model / usage / todos"]
    EVQ["event queue<br/>串行化 + 合帧"]
  end
  subgraph L3["呈现层"]
    MODE["jcode-chat-mode<br/>只读转录 buffer"]
    REN["renderer<br/>text props / overlays / markers"]
    INP["jcode-input-mode<br/>独立输入 buffer"]
    PN["panels<br/>todos / side panel / usage"]
  end
  subgraph L4["交互层"]
    CMD["commands<br/>jcode-emacs-* / slash 等价"]
    KEYS["keymap / menu / transient 提示"]
    PICK["session picker<br/>completing-read / tabulated-list"]
  end
  C --> RPC --> REG
  TR --> C
  REG --> ST --> EVQ --> REN --> MODE
  EVQ --> PN
  INP --> RPC
  CMD --> RPC
  PICK --> RPC
  KEYS --> CMD
```

分层规则：

- **codec 不碰 buffer**，**renderer 不发请求**；两者只通过 session struct 与事件分发连接。
- 所有 UI 变更都在 `jcode-emacs--with-ui` 宏内（`inhibit-read-only` + `with-silent-modifications` + `save-excursion` + `atomic-change-group`），保证 undo 干净、光标不跳。
- 所有请求都经 `rpc`，带 `id` 与超时；响应通过 `reply_to` 回到回调，避免全局状态。

### 4.2 包结构（实现产物，见 IMPLEMENTATION_PLAN.md）

```text
emacs-ui/
├── jcode-emacs.el                  ; 入口：autoload、defgroup、连接/建会话命令
├── jcode-emacs-pkg.el              ; package metadata（Package-Requires / Version）
├── lisp/
│   ├── jcode-emacs-transport.el    ; 子进程/socket、分帧、重连
│   ├── jcode-emacs-protocol.el     ; 请求构造、事件结构访问器、版本协商
│   ├── jcode-emacs-session.el      ; session struct、registry、turn 状态机
│   ├── jcode-emacs-render.el       ; 文本/消息/tool/usage 渲染原语
│   ├── jcode-emacs-chat-mode.el    ; major mode、折叠、按钮、imenu
│   ├── jcode-emacs-input.el        ; 输入 buffer、发送、草稿、历史
│   ├── jcode-emacs-tools.el        ; 工具卡片、diff、输出截断
│   ├── jcode-emacs-sessions.el     ; picker、create/attach/fork/archive
│   ├── jcode-emacs-panels.el       ; todos、side panel、usage/header-line
│   └── jcode-emacs-commands.el     ; 全部交互命令与 keymap
├── test/                           ; ert：codec、状态机、渲染快照、fixtures
├── Makefile                        ; emacs -Q -batch 跑 ert + checkdoc
└── README.md                       ; 安装、配置、与 TUI 的差异说明
```

不引入第三方运行时依赖：只用 Emacs 内置 `json`、`cl-lib`、`seq`、`subr-x`、`special-mode`；`markdown-mode`/`magit-section` 仅作为可选增强（见 ADR-0005）。

### 4.3 运行时状态模型

```elisp
(cl-defstruct (jcode-emacs--session (:constructor jcode-emacs--session-create))
  id                      ; session_id（daemon 真相的句柄）
  title display-title
  buffer                  ; 转录 buffer（只读，命名 *jcode: <display-title> (<short-id>)*）
  input-buffer            ; 输入 buffer
  process                 ; 子进程或 network process
  transport               ; 'stdio | 'socket
  next-id                 ; 请求 id 计数器
  pending                 ; id -> (callback . deadline)
  capabilities            ; hello_ok.capabilities 集合
  server-version          ; hello_ok.server
  status                  ; session_status.status 原样字符串
  turn                    ; nil | (plist :active :stopped :reason :started-at)
  model provider reasoning-effort
  usage                   ; 最近一次 token_usage
  todos                   ; 最近一次 todo_state
  side-panel              ; 最近一次 side_panel_state
  applets                 ; 最近一次 applet_state
  stream                  ; 当前流式消息的 marker/累积状态
  request-seq             ; 发送顺序（用于 MessageAccepted 对应）
  last-error)
```

关键点：

- `session` 只保存**快照**与**渲染锚点**（marker），不保存可回写的会话真相。
- 关闭 buffer ≠ 关闭 daemon session；`kill-buffer` 只 `detach_session` 并结束子进程。
- `session-id` 是唯一键；从 `Sessions`、`Attached`、`History` 三处获得同一 id。

### 4.4 数据流

#### 4.4.1 发送一条消息

```mermaid
sequenceDiagram
  participant U as 用户
  participant I as input buffer
  participant S as session
  participant B as api-bridge
  participant D as daemon
  U->>I: RET (jcode-emacs-send)
  I->>S: 取草稿；本地插入 "› " 用户气泡（pending face）
  I->>B: {"v":1,"id":n,"req":"send_message",...}
  B->>D: legacy message
  D-->>B: 接受
  B-->>S: {"ev":"ok","reply_to":n}
  D-->>B: message_accepted
  B-->>S: {"ev":"message_accepted"}  ; 用户气泡转为已接受
  D-->>B: text_delta / tool_* / ...
  B-->>S: 流式事件
  S->>S: 50ms 合帧后写入转录 buffer
  D-->>B: turn_done
  B-->>S: {"ev":"turn_done","success":true}
  S->>S: 关闭流式块、更新 header-line、恢复输入可用
```

设计要点：

- **乐观渲染**：用户消息立即显示为 “queued” face；收到 `message_accepted` 才转为普通用户气泡；`peer_user_message` 用于其他 attach 的客户端输入。
- **发送顺序**：`request-seq` 记录发送序号，`message_accepted` 按 FIFO 结算最早未确认的本地气泡（事件本身不带内容，无法直接匹配）。
- **turn 边界**只由 `turn_done` / `turn_stopped` 决定；`text_done` 只是单条 assistant 消息（可能一个 turn 内多次）。
- 若 `turn_done.success = false` 或 `turn_stopped`，插入状态行（`jcode-emacs-error-face`），不写入 assistant 文本。

#### 4.4.2 流式渲染

- `text_delta`：追加到 `stream` 累积串，并打上 `jcode-emacs--stream-pending` 标记；由 idle timer（默认 0.05s）统一写入 buffer，避免每个 delta 都触发布局/字体化（ADR-0003）。
- `text_replace`：用累积串的全文替换（回滚语义）；空串表示撤回该消息（即使已 `text_done`）。
- `reasoning_delta` / `reasoning_done`：渲染为 dim/italic 的独立块，默认折叠，可 `TAB` 展开。
- `tool_start` → 插入工具卡片头（名称 + 状态 spinner）；`tool_input_delta` 追加参数（等宽、截断）；`tool_exec` 更新为 running；`tool_output_delta` 追加输出；`tool_done` 落定结果与 error。
- 所有卡片都以 `call_id` 为键存 overlay/buffer-local hash，保证并行工具调用（API 明确支持乱序）互不串扰。

#### 4.4.3 历史与重连

- attach 成功后主动发 `get_history`，用 `History`（`role`、`content`、`tool`、`response_stats`、`images`）重建转录；`history_message_index` 处理图片锚点。
- `session_recovery` 表示上次异常中断，需要用户确认是否续跑（与 TUI 一致：由客户端决定是否发送 continuation，bridge 不会自动发）。
- 子进程异常退出：标记 buffer header “disconnected”，提供 `jcode-emacs-reconnect`；重连后重新 `attach_session` + `get_history`，保留 buffer 内已有内容并插入分隔线（不重复历史，按 message 计数去重）。
- 自动重连采用有限指数退避：初始 0.1s，每次 ×2，上限 5s，最多 5 次（`jcode-emacs-reconnect-*` 可配）；重连次数在状态字符串中暴露，`hello_ok` 成功后清零。socket 连接失败直接落到 `disconnected` 并带可读 `last-error`，不无限停在 `connecting`。

## 5. 与 jcode-tui 的一致性策略

1. **同一状态机**：turn 生命周期、session status、工具卡片状态、todo 状态、usage 语义都直接来自 API 事件，不做二次推断。
2. **同一信息优先级**：header-line 显示 `模型 · 状态 · context 使用率 · turn 耗时`（TUI 的 info widget/footer 语义）；`todo` 面板与 side panel 通过专用 buffer 呈现，等价于 TUI 的 alt+x / alt+m。
3. **原生交互替代终端交互**：TUI 的滚动/复制/选择模式在 Emacs 中由原生移动、`isearch`、`rectangle`、折叠替代；不再实现 copy-selection 模式。
4. **键位不复刻**：Emacs 用 `C-c j` 前缀 + 结构化命令；同时提供 `jcode-emacs-tui-keymap` 可选 minor mode，映射 TUI 的常用动作（见 PARITY.md §4）。
5. **差异显式化**：所有“无法一致”的点写进 `PARITY.md` 的 Known Gaps，而不是静默缺失。

## 6. 非功能需求

### 6.1 性能

- 流式吞吐：合并写入 ≥ 20k deltas/s 不阻塞输入；单帧 > 256 KiB（历史/大工具输出）单独处理，避免反复扩大 buffer。
- 转录 buffer 使用 marker + 局部 `add-text-properties`，禁止每次事件全量 re-font-lock；大工具输出默认截断到 `jcode-emacs-tool-output-limit`（默认 8 KiB 可见，其余折叠）。
- 历史渲染分批（`run-with-idle-timer` 分片），保证 1 万条消息的 session 在 1s 内可交互。

### 6.2 稳定性

- filter 内禁止 `read-*` 阻塞式交互（会卡住进程读取）；权限/确认走队列 + timer（ADR-0003/0006）。
- 单个畸形帧只记日志并跳过，不断连接；连续 N 个错误帧才断开。
- 子进程退出码、stderr 收集到 `*jcode-emacs-log*`；`debug-on-error` 下保留原始帧。
- `kill-buffer`/`kill-emacs` 清理：`detach_session` → `delete-process` → 取消 flush/spinner/reconnect timer → 从 session registry 移除（不 archive）；`--cleanup-on-eof` 仅在“本 Emacs 创建了该 session”时启用。
- 纯 socket 模式不解析 `jcode` 二进制；仅 `--stdio` 子进程模式要求可执行文件存在。

### 6.3 安全

- 启动子进程用 `make-process :command (list jcode "api-bridge" "--stdio")`，不经 shell，避免注入。
- 图片（`RenderedImage`，base64）限制单张大小（默认 4 MiB），超限只显示占位符；不自动 `browse-url`。
- **工具执行是 unattended 的**（无权限提示，见 ADR-0006）：README 必须显著提示这一点，并说明 `jcode-emacs-*` 不提供“批准”能力。

### 6.4 兼容性

- Emacs ≥ 27.1（`json-parse-buffer`）；推荐 28+。GNU/Linux 与 macOS；Windows 不支持（`api-bridge` 为 `cfg(unix)`）。
- 协议：`v=1`；遇到 `v` 不等于 1 的帧，显示错误并停止该连接；`hello` 用 `min_version=1,max_version=1` 协商。
- 未知事件（`ev:"unknown"` 或未识别字符串）静默跳过并计数，不报错。
- `jcode` 可执行文件路径可配置；启动前 `jcode --version` 探测失败时给出明确错误，不静默降级。

### 6.5 可定制性

- 所有 face 放入 `jcode-emacs-faces` group；颜色从 TUI 的语义色（`crates/jcode-tui-style`）映射，而不是硬编码 ANSI。
- 所有行为开关用 `defcustom`：`jcode-emacs-jcode-command`、`jcode-emacs-transport`、`jcode-emacs-prefix`、`jcode-emacs-tool-output-limit`、`jcode-emacs-stream-flush-interval`、`jcode-emacs-reconnect-max-attempts`、`jcode-emacs-reconnect-initial-delay`、`jcode-emacs-reconnect-max-delay`、`jcode-emacs-reconnect-backoff-factor`、`jcode-emacs-archive-on-kill`。

## 7. 已知差距与后续（不在本设计内实现）

| 差距 | 影响 | 处置 |
| --- | --- | --- |
| API 路径不提供 `permission_request` | Emacs 无法批准/拒绝工具调用 | v1 明确记录；如需权限门禁，另开 Rust 任务给 bridge 增加 `permissions` capability（超出本设计范围） |
| `applet_state` 只有 snapshot | 富交互 applet 只能只读渲染 | v1 文本摘要 + 简单 action 按钮；复杂 applet 留待 v2 |
| `side_panel` 是 Markdown 页面 | 依赖可选 `markdown-mode` | 无 `markdown-mode` 时按 `fundamental-mode` 纯文本渲染 |
| 无 ACP/编辑器内联 diff 协议 | 不能像 Zed 那样把编辑写回宿主 | 只读渲染 diff（`diff-mode` face），编辑仍由 agent 工具完成 |

## 8. 决策索引

见 [DECISIONS.md](./DECISIONS.md)：

- ADR-0001 传输方式：`api-bridge --stdio` 为主，API socket 可选
- ADR-0002 渲染模型：`special-mode` + text properties/overlays，不用 org/widgets/comint
- ADR-0003 并发与事件循环：单线程 filter + timer 合帧
- ADR-0004 会话拓扑：一 session 一连接一 buffer
- ADR-0005 依赖与打包：零第三方依赖，Emacs 27.1+
- ADR-0006 权限与确认交互：minibuffer 队列 + unattended 工具语义

## 9. 里程碑

见 [IMPLEMENTATION_PLAN.md](./IMPLEMENTATION_PLAN.md)：M0 骨架与协议 → M1 转录与流式 → M2 工具与取消 → M3 会话与面板 → M4 打磨与测试。
