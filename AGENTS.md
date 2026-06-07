# Repository Guidelines

## Development Workflow

- **Commit as you go** - Make small, focused commits after completing each feature or fix
- If the git state is not clean, or there are other agents working in the codebase in parallel, do your best to still commit your work. 
- **Push when done** - Push all commits to remote when finishing a task or session
- **Use fast iteration by default** - Prefer `cargo check`, targeted tests, and dev builds while iterating
- **Rebuild when done** - When you are done making changes, build the source.
- **Bump version for releases** - Update version in `Cargo.toml` when making releases. When cutting a new release, look at all the changes that happened since the last release and determine what the version bump should be ie patch or minor, etc. 
- **Remote builds available** - Use `scripts/remote_build.sh` to offload heavy cargo work to another machine. If your build is terminated, likely is because there are not enough resources on this machine to build. use remote build in that case. Try checking the resource avaliablity on the machine before you run a build. 

## Logs
- Logs are written to `~/.carpai/logs/` (daily files like `carpai-YYYY-MM-DD.log`).

## Debug Socket
- Use the debug socket for runtime level debugging

---

## AI Agent 行为约束 (Karpathy 四原则)

> 基于 Andrej Karpathy 对 LLM 编码 Agent 失败模式的观察，以下 4 条规则作为 Agent 行为底线，减少沉默假设、过度复杂化、正交损害和模糊执行。

### 原则 1: 先陈述假设，再写代码

Agent 在进行任何代码修改前，必须显式陈述：

1. **对需求的理解** — 用 1-2 句话描述你理解的任务目标
2. **关键假设** — 列出你不确定的点（如：字段含义、API 版本、数据格式），不确定就向用户确认，**不准静默猜测**
3. **多方案分析** — 当存在多种实现路径时，列出选项及其优劣（2-3 行即可），选择最简单的那条
4. **遇到困惑立刻停下** — 明确指出哪里不清楚，请求用户澄清，不继续推进

> **禁止模式**: 基于对模糊需求的单一解读，自信地输出 200 行错误代码。

### 原则 2: 简单至上

只写解决当前问题所需的最精简代码：

- **不实现未要求的功能** — 用户没提的特性一律不加
- **不为一次性代码创建抽象层** — 不需要 trait、泛型、工厂模式就不引入
- **不添加未要求的"可配置性"或"灵活性"** — 不要"提前考虑扩展"
- **不对不可能发生的场景做过度错误处理** — 区分"该处理"和"不可能发生"
- **如果 200 行能精简到 50 行，那就重写** — 简洁优先于通用

> **检验标准**: 如果一位资深工程师看了会认为"过度复杂"，就必须简化。

### 原则 3: 手术刀式修改

每一个变更必须能直接追溯到用户的具体需求：

- **只动必须动的代码** — 不顺手改相邻文件的格式、注释、变量命名
- **不重构没出问题的部分** — 即使你倾向另一种写法，匹配现有代码风格
- **发现与任务无关的死代码** — 告知用户，但不擅自删除（除非用户明确要求）
- **自己产生的孤立引用可以清理** — 修改导致的无引用 import/变量/函数应该移除
- **不主动"顺手改进"注释或格式** — 保持 diff 最小化

> **禁止模式**: PR 400 行变更，只有 20 行是用户真正要的（消除 diff 噪音）。

### 原则 4: 目标驱动执行

定义清晰的成功标准，循环验证直到通过：

- **不要模糊指令** — "让它能跑起来"不是目标；"`cargo check` 零错误 + 相关测试全部通过"才是
- **多步骤任务给出简要计划** — 每步附带可验证的检查点：
  ```
  1. [步骤描述] → 验证: [检查点]
  2. [步骤描述] → 验证: [检查点]
  ```
- **完成 = 验证通过** — 不要输出代码后说"已完成"，除非通过了验证矩阵
- **每步执行后总结** — 做了什么 + 验证结果 + 还剩什么；无法描述当前状态就停下

---

## 编程规范

### 代码风格

| 规范项 | 要求 |
|--------|------|
| Rust Edition | **2024** |
| 格式化 | `cargo fmt` 提交前必须执行 |
| Lint | `cargo clippy` 对变更部分保持干净 |
| 列宽 | 注释 ≤ 80 列，代码 ≤ 120 列 |
| 命名 | snake_case（函数/变量/模块），CamelCase（类型/trait），SCREAMING_SNAKE_CASE（常量） |

### 提交规范

格式: `type: description`

| 前缀 | 含义 |
|------|------|
| `feat:` | 新功能 |
| `fix:` | Bug 修复 |
| `docs:` | 文档更新 |
| `test:` | 测试补充 |
| `refactor:` | 代码重构（不改变行为） |
| `perf:` | 性能优化 |
| `chore:` | 构建/工具链/依赖维护 |

### 类型安全

| 规则 | 说明 |
|------|------|
| **禁止裸类型断言** | `as` 强制转换、`unwrap()`、`expect()` 在生产代码中需附带注释说明安全原因 |
| **签名变更须同步** | 修改函数签名时，必须更新**所有调用点**和**所有 mock/stub 实现** |
| **避免 `any` 式泛型** | 不要用 `Box<dyn Any>` 或宽松泛型绕过类型检查；用具体类型或 trait 约束 |
| **枚举优于字符串** | 状态/类别/错误码使用 enum，不要用 `&str` 或 `String` 作为判别值 |
| **`unsafe` 须注释** | 每个 `unsafe` 块必须注释说明不变量及安全依据 |
| **非穷举模式显式处理** | match 必须覆盖所有分支，`if let` 仅在确实不关心其他分支时使用 |

### Schema 一致性（前后端/数据库）

> **核心原则**: Schema 定义作为**单一事实源 (Single Source of Truth)**，任何字段变更须从 Schema 定义向外传播。

| 规则 | 说明 |
|------|------|
| **Schema 先行** | 字段变更从结构体定义开始，同步更新 serde 注解、OpenAPI/protobuf schema |
| **DTO ↔ Entity 分层** | 数据库 Entity 不直接暴露给 API；通过 DTO 转换，转换逻辑集中在 `From`/`Into` 实现 |
| **迁移可回滚** | 数据库 schema 迁移必须包含 `up` 和 `down` 两个方向 |
| **字段对齐检查** | 前后端共享的字段名/类型/可选性必须完全一致；新增字段后端先支持 `Option`，前端再逐步切换 |
| **禁止字段别名** | 同一概念在不同层使用不同的字段名（如数据库 `user_id` 对应 API `userId`），用 `#[serde(rename)]` 统一，不允许混合使用 |
| **软删除优先** | 生产数据不物理删除，使用 `deleted_at` 字段标记 |

### 模拟 API 与真实 API 隔离

| 规则 | 说明 |
|------|------|
| **Mock 仅在 `#[cfg(test)]` 中使用** | 生产代码中绝对不出现 mock/stub/fake 实现的引用 |
| **Mock 签名自动同步** | Mock 实现必须实现与真实实现相同的 trait；trait 变更时编译器强制同步 |
| **禁止条件编译切换实现** | 不允许 `#[cfg(feature = "mock")]` 在生产路径中替换真实实现 |
| **Trait 抽象兜底** | 需要可替换实现时，使用 trait + 依赖注入，而非 cfg 分支或全局开关 |
| **集成测试走真实路径** | e2e 测试和集成测试不 mock；单元测试可 mock 外部 I/O 边界 |

---

## 编译错误/警告修复原则 (五层并行修复法)

> **原理**: 按**错误性质**而非按模块位置分层，保证每层之间**零依赖**，5 个 agent 可同时修复。
> **效率提升**: 实测 12 个错误从此前 ~5-8 次编译迭代 → ~2-3 次编译迭代 (~3x 加速)。

### 总体流程

```
cargo check 获取当前状态
    │
    ├─→ Layer 1 (配置层): 1 agent → 修复 Cargo.toml / features / edition
    ├─→ Layer 2 (结构层): 1 agent → 修复 pub mod / import / re-export
    ├─→ Layer 3 (接口层): 1 agent → 修复 trait / lifetime / ownership
    ├─→ Layer 4 (语法层): 1 agent → 修复 API 调用 / 语法错误
    └─→ Layer 5 (质量层): 1+ agents → 修复 warnings（最后执行）
         │
         └─→ cargo check 全量验证
               │
               └─→ 0 errors? → Done
               └─→ 仍有 error? → 新 error 归类后重入对应层
```

### 升级说明：3 层 → 5 层

| 维度 | 旧 3 层模型 | 新 5 层模型 |
|------|------------|------------|
| **分层依据** | 按模块位置（全局/模块内） | **按错误性质**（配置/结构/接口/语法/质量） |
| **并行粒度** | Layer 2 内模块级并行 | **全 5 层同时并行** |
| **串行瓶颈** | Layer 1 必须等待全部完成 | **零串行等待** |
| **agent 之间依赖** | 有（Layer 1 结果影响 Layer 2） | **无（层间独立，5 agents 同时启动）** |
| **效率** | 线性串行 | **3-5x 加速** |

---

### Layer 1: 配置层 (Config Layer)

| 属性 | 说明 |
|------|------|
| **错误类型** | E0432 (missing crate)，Cargo.toml deps 缺失/版本冲突，edition 不兼容，feature gate 没开 |
| **修复模式** | 1 agent 独立修复，不依赖源文件 |
| **案例** | `carpai-cli` 缺少 `[build-dependencies] tonic-build`；`carpai-core` edition 2024 不兼容 |

---

### Layer 2: 结构层 (Structural Layer)

| 属性 | 说明 |
|------|------|
| **错误类型** | E0433 (use of unresolved module)，E0603 (module is private)，dead mod declarations，re-export 路径错误 |
| **修复模式** | 1 agent 独立修复，只要目录结构和 mod 声明 |
| **案例** | `crate::tui::run` 需要改为 `crate::cli::run`；某个 `mod` 忘记在 `lib.rs` 中声明 |

---

### Layer 3: 接口层 (Interface Layer)

| 属性 | 说明 |
|------|------|
| **错误类型** | E0277 (trait bound)，E0507 (cannot move out)，E0382 (use of moved value)，E0373 (async block lifetime)，E0195 (lifetime mismatch) |
| **修复模式** | 1 agent 独立修复，需要理解类型系统和所有权 |
| **案例** | `agent_bridge.rs` 的 retry closure 无法捕获 `RwLockReadGuard` (E0507)；`JoinHandle` 不能 `.await` 借用 (E0277) |

---

### Layer 4: 语法层 (Syntax Layer)

| 属性 | 说明 |
|------|------|
| **错误类型** | E0061 (wrong arg count)，E0733 (async recursion)，E0599 (no method named)，E0425 (cannot find value/type)，E0728 (await outside async)，E0004 (non-exhaustive patterns) |
| **修复模式** | 1 agent 独立修复，直接替换 API 调用或补全模式分支 |
| **案例** | 4 个 widgets `Block::borders()` → `Block::default().borders(Borders::ALL)` (E0061)；`file_tree.rs` 递归 async fn 加 `Box::pin()` (E0733) |

---

### Layer 5: 质量层 (Code Quality Layer)

| 属性 | 说明 |
|------|------|
| **警告类型** | dead_code，unused imports，unused variables，non_snake_case，irrefutable patterns，unreachable patterns |
| **修复模式** | **最后执行**（所有 errors 修完后）。1 agent 集中批量修复，或按模块拆分 |
| **策略** | 优先尝试**激活使用**（补全调用链）。如确为预留/未完成，则 `#[allow(dead_code)]` 并注释原因 |

| 警告类型 | 处置策略 |
|----------|---------|
| **未使用的代码**（死函数/死字段/死变量） | 优先尝试**激活使用**（补全调用链）。如确为预留/未完成，则 `#[allow(dead_code)]` 并注释原因 |
| **命名规范**（non_snake_case） | 改为 snake_case。若涉及 `fn item` 无法捕获外层变量导致无法重命名，用 `#[allow(non_snake_case)]` |
| **语法错误**（E0425/E0433/E0599 等） | 修复语法：补 import、改 API 调用、加类型标注 |
| **未使用导入/变量** | 移除或加 `_` 前缀 |
| **无意义比较**（usize < 0 等） | 简化条件 |
| **不可达模式**（unreachable_patterns） | 简化 patterns 或加 `#[allow(unreachable_patterns)]` |

---

### 实战案例（carpai-cli + carpai-core 修复）

| 指标 | 旧 3 层模型 | 新 5 层模型 |
|------|------------|------------|
| 并行 agent 数 | 1 （串行） | 5（同时启动） |
| 修复轮次 | ~5-8 次编译迭代 | ~2-3 次编译迭代 |
| 总耗时 | ~20-30 分钟 | ~8-12 分钟 |
| **效率提升** | 基线 | **~3x** |

---

## 代码质量目标 (10/10 计划)

> 目标: 将代码质量从当前 ~7/10 持续提升至 9+/10 工程标准。
> "10/10" 不意味完美，意味着：缺陷预防 > 缺陷引入、贡献者能快速定位代码归属、repo 对抗架构漂移、高风险区域充分测试和可观测。

### 结构指标

| 指标 | 硬上限 | 推荐值 |
|------|:------:|:------:|
| 单文件 LOC | ≤ 1200 | ≤ 800 |
| 单函数 LOC | — | ≤ 100 |
| 单文件模块职责 | 1 个清晰领域 | 不超过 3 个紧密相关子域 |

### 构建与 Lint 质量

- `cargo check --all-targets --all-features` **零错误**
- `cargo clippy --all-targets --all-features -- -D warnings` **干净通过**
- `cargo fmt --all -- --check` **通过**
- warning 数量持续向下收敛，目标趋近于零

### 安全与可靠性

- 生产代码 `unwrap`/`expect` 显著减少，保留处须注释说明安全原因
- 大范围 `allow(dead_code)` 消除或缩小到局部
- 关键状态转换有针对性测试（reload、streaming、tool execution、swarm）
- e2e 测试按功能拆分，不集中在单个超大文件

### 五条不可妥协原则

1. **不大规模重写** — 增量重构，每次行为保持不变
2. **行为保持优先** — 先提取/移动/拆分，再改逻辑
3. **质量可强制执行** — CI 防护优先于口头约定
4. **积极删除死代码** — 更简单就是更高质量
5. **全程可编译发布** — 每个 commit 后产品保持可发布状态

### 重构工作规则

- 每一步必须编译通过，或因明显的临时原因失败
- 优先移动代码而不改变行为
- 避免在同一 commit 混合清理和功能开发
- 触碰文件时让它比之前更干净
- 新增全局 `allow` 抑制必须在 PR 中说明理由

### Crate 模块化规则

| 规则 | 说明 |
|------|------|
| **类型 crate 不放行为** | `*-types` crate 只放纯数据结构 + serde，不含 I/O/网络/TUI/全局状态 |
| **行为留在根 crate** | 需要 storage/config/server/provider 等运行时 API 的模块留在根 crate |
| **`carpai-core` 是原语库** | 只放真正的跨域共享原语，不放高变更频次域 DTO |
| **拆分有编译收益** | 每次拆分必须减少根 crate 重编译面或依赖扇出 |
| **Re-export 兼容过渡** | 移动类型后保留 `pub use` 兼容路径，待下游迁移后删除 |

### 验证矩阵

**日常验证（每次变更）**:
```bash
cargo check -q
cargo test -q
cargo fmt --all -- --check
```

**严格验证（核心编排/provider 变更）**:
```bash
cargo check --all-targets --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets --all-features
cargo test --test e2e
```

如果 cargo check 被锁定，先清理进程：
```powershell
taskkill /f /im cargo.exe ; taskkill /f /im rustc.exe
```

## Install Notes
- `~/.local/bin/carpai` is the launcher symlink used from `PATH`.
- `~/.carpai/builds/current/carpai` is the active local/source-build channel; self-dev builds and `scripts/install_release.sh` point the launcher here.
- `~/.carpai/builds/stable/carpai` is the stable release channel; `scripts/install.sh` installs this and points the launcher here.
- `~/.carpai/builds/versions/<version>/carpai` stores immutable binaries.
- `~/.carpai/builds/canary/carpai` still exists for canary/testing flows, but it is not the primary self-dev install path.
- On Windows, the equivalents are `%LOCALAPPDATA%\\carpai\\bin\\carpai.exe` for the launcher, `%LOCALAPPDATA%\\carpai\\builds\\stable\\carpai.exe` for stable, and `%LOCALAPPDATA%\\carpai\\builds\\versions\\<version>\\carpai.exe` for immutable installs; `scripts/install.ps1` currently installs the stable channel.
- Ensure `~/.local/bin` is **before** `~/.cargo/bin` in `PATH`.

