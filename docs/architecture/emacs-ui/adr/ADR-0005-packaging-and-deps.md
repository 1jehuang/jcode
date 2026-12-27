# ADR-0005：依赖、打包与最低 Emacs 版本

- Status: Accepted
- Date: 2026-12-27
- Related: ARCHITECTURE.md §4.2、§6.4、§6.5

## Context

目标用户是 Emacs 用户，环境差异大：Emacs 版本（27/28/29/30）、包管理器（package.el、straight、elpaca）、是否使用 `use-package`、是否安装 `markdown-mode`/`magit`/`evil`。

插件需要：

- 加载快（不能拖慢启动）；
- 无第三方硬依赖（否则安装门槛高、版本冲突）；
- 可按文件/按需加载；
- 可被 `package-lint`、`checkdoc`、`ert` 验证；
- 不污染用户 keymap。

## Decision

1. **最低 Emacs 27.1**（`json-parse-buffer`、`make-process :coding`、`seq` 稳定）；推荐 28+。在 `jcode-emacs.el` 头部声明 `;; Package-Requires: ((emacs "27.1"))`。
2. **零第三方硬依赖**。只用内置库：`json`、`cl-lib`、`seq`、`subr-x`、`special-mode`、`button`、`diff-mode`（face 复用）。
3. **可选增强**通过 `with-eval-after-load` / 运行时探测启用：
   - `markdown-mode`：Markdown 渲染；
   - `magit`/`projectile`/`project.el`：项目根与文件跳转（默认用内置 `project.el`）。
4. **文件拆分 + autoload**：入口 `jcode-emacs.el` 只放 `defgroup`、`defcustom`、autoload 声明与 `require` 编排；重逻辑在 `lisp/` 下按模块加载（`jcode-emacs-load-module`）。
5. **安装形态**：仓库内 `emacs-ui/` 目录可直接 `(add-to-list 'load-path ".../emacs-ui")` + `(require 'jcode-emacs)`；同时提供 `jcode-emacs-pkg.el` 与 `Makefile`（`make test`、`make lint`），便于后续发布到 MELPA/ELPA。
6. **keymap 礼仪**：只用 `C-c j` 前缀与 `jcode-emacs-mode-map`（`special-mode` 派生），不覆盖全局键；可选 `jcode-emacs-tui-keymap-mode` 显式开启。
7. **测试**：`emacs -Q -batch -L . -L test -l ert -l jcode-emacs-test-all -f ert-run-tests-batch-and-exit`；CI 在 Emacs 27.1/28.2/29.4 三档运行。

## Alternatives

| 方案 | 优点 | 缺点 |
| --- | --- | --- |
| **零依赖 + 27.1（选中）** | 安装门槛低；版本兼容面广 | 部分渲染需自实现（Markdown 轻量高亮） |
| 依赖 `markdown-mode` + `magit-section` + `dash`/`s` | 开发快、效果好 | 强制安装、版本冲突、启动变慢 |
| 单文件 `jcode-emacs.el` | 分发最简单 | 文件巨大、加载慢、测试困难 |
| 要求 Emacs 29+（内置 `eglot`/`jsonrpc` 风格） | 可用新 API | 排除大量用户；`json-parse-buffer` 已足够 |

## Consequences

- 正面：`(require 'jcode-emacs)` 秒开；不干扰用户已有配置。
- 负面：Markdown/diff 渲染质量不如专用包；需要可选集成层。
- 负面：需维护 27.1 的兼容分支（例如 `string-empty-p` 可用，但 `if-let*` 需注意 26+ 已支持）。
- 兼容：若未来 harness API 需要新特性，用 capability 探测而非提高 Emacs 版本要求。
