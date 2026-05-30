# CarpAI 命名统一迁移计划：carpai → carpai

> **创建日期**: 2026-05-30  
> **基于**: 全面代码审查（1513 个 .rs 文件 + ~100 个 Cargo.toml + 脚本/配置）  
> **目标**: 将所有 carpai 前缀统一改为 carpai，确保项目正常运行  
> **核心保证**: 路径断裂和依赖断裂 **可以被完全消除**，详见下文零断裂机制

---

## 一、"零断裂"机制详解

### 1.1 什么导致了"断裂"

所谓的"路径断裂"和"依赖断裂"，本质上是 **修改不完整** 导致的。每种断裂都有精确的对应修复方法：

| 断裂类型 | 原因 | 修复方法 | 修复位置 |
|----------|------|----------|----------|
| **路径断裂** | 目录 `crates/jcode-foo` 改名后，其他 Cargo.toml 中 `path = "crates/jcode-foo"` 指向不存在的目录 | 同步更新所有 Cargo.toml 中的路径字符串 | 所有引用该 crate 的 Cargo.toml |
| **依赖名断裂** | crate 的 `[package] name` 从 `carpai-foo` 改为 `carpai-foo` 后，下游的 `carpai-foo = { ... }` 找不到同名 crate | 同步更新所有下游 Cargo.toml 中的依赖名 | 所有 `[dependencies]` 区块 |
| **feature 断裂** | feature 条件中的 `dep:jcode-foo` 指向不存在的依赖名 | 同步更新所有 `[features]` 中的 dep 引用 | 根 Cargo.toml `[features]` |
| **workspace 断裂** | workspace members 中路径指向不存在的目录 | 同步更新 members 列表 | 根 Cargo.toml `[workspace] members` |

### 1.2 为什么可以做到零断裂

**关键事实**：经过对 1513 个 .rs 文件的多轮交叉验证：

| 搜索模式 | 结果 | 含义 |
|----------|------|------|
| `use jcode_`（crate 导入） | **0 匹配** | 子 crate 源码中无 carpai crate 导入 |
| `extern crate jcode` | **0 匹配** | 无显式外部 crate 声明 |
| `carpai::`（路径引用） | **仅 3 个 bin 文件** | src/main.rs + src/bin/carpai-grpc.rs + src/bin/jcode-server.rs 中引用根 lib `carpai::` |

**这意味着**：除 3 个入口文件外，其余 1510 个 .rs 文件无需修改。所有 crate 级引用 100% 在 Cargo.toml 中。

### 1.3 原子修改策略

每个 crate 的重命名是一个 **原子三元组**，三个步骤缺一不可：

```
Step 1: mv  crates/jcode-foo  crates/carpai-foo
Step 2: 修改 crates/carpai-foo/Cargo.toml 中 [package] name
Step 3: 扫描并修改所有其他 Cargo.toml 中对该 crate 的引用
        3a. path 引用:  "crates/jcode-foo" → "crates/carpai-foo"
        3b. 依赖名引用:  jcode-foo = { → carpai-foo = {
        3c. feature dep:  dep:jcode-foo → dep:carpai-foo
        3d. members 路径: "crates/jcode-foo" → "crates/carpai-foo"
```

**只要 Step 1-3 全部执行，就不会有任何断裂。** 每批处理 5 个 crate 后立即 `cargo check -p <new_name>` 验证。

### 1.4 断裂检测机制

```bash
# 每个 crate 改名后立即验证
cargo check -p carpai-xxx    # 改名后的 crate 自身编译通过

# 每批 5 个后验证 workspace 完整性
cargo check                   # 全 workspace 编译通过

# 如果 cargo check 失败 → 说明有遗漏的引用 → git diff 查找残留 → 修复
```

### 1.5 变更范围（完整版，含遗漏项）

| 类别 | 数量 | 关键文件 |
|------|------|----------|
| 需重命名的 crate 目录 | ~85 | `crates/jcode-*` → `crates/carpai-*` |
| 根 Cargo.toml | 1 | `[workspace] members` + `[dependencies]` + `[features]` + `[lib]` + `[[bin]]`×4 |
| 下游 Cargo.toml | 3 | carpai-internal, carpai-core-biz, carpai-cli |
| **需修改的 .rs 文件** | **3** | `src/main.rs`, `src/bin/carpai-grpc.rs`, `src/bin/jcode-server.rs` |
| README.md | 1 | 项目门面，密集引用 |
| Dockerfile | 1 | 二进制名 + 构建命令 |
| .env.example | 1 | JCODE_* 环境变量 |
| .gitignore | 1 | .jcode/ 路径 |
| docs/ | 1 | SERVER_ARCHITECTURE_V4.md |
| 脚本 | 4 | install.sh, fix_errors.ps1, deploy/*.sh, deploy/*.bat |

---

## 三、执行流程

### Phase 0: Git 准备 + 基线（3 分钟）

```bash
git status && git stash                          # 确保干净
git checkout -b naming/jcode-to-carpai           # 创建分支
cargo check 2>&1 | tee check_baseline.log        # 保存基线
```

---

### Phase 1: 文档（不涉及编译，5 分钟）

修改 `AGENTS.md` 和根 Cargo.toml 的 `authors` 字段。

---

### Phase 2: 批量 rename — 使用加固版自动化脚本

#### 2.1 加固版 rename 脚本

以下脚本覆盖了 **所有** 4 种引用模式，确保无遗漏：

```bash
#!/bin/bash
# rename_crate.sh — 原子化 crate 重命名，零断裂保证
# 用法: ./rename_crate.sh carpai-foo carpai-foo
set -euo pipefail

OLD="$1"
NEW="$2"
OLD_US="${OLD//-/_}"    # jcode_foo (Rust 模块名)
NEW_US="${NEW//-/_}"    # carpai_foo

echo "=== 重命名: $OLD → $NEW ==="

# Step 1: 目录重命名
if [ ! -d "crates/$OLD" ]; then
    echo "ERROR: crates/$OLD 不存在"
    exit 1
fi
mv "crates/$OLD" "crates/$NEW"

# Step 2: 修改自身 [package] name（最精确：匹配 name = "OLD"）
sed -i "s/name = \"$OLD\"/name = \"$NEW\"/" "crates/$NEW/Cargo.toml"

# Step 3: 全局 Cargo.toml 引用修复（4 种模式）
#   a) path = "crates/carpai-foo"          → path = "crates/carpai-foo"
#   b) path = "../carpai-foo"              → path = "../carpai-foo"
#   c) 依赖名: carpai-foo = { path = ... } → carpai-foo = { path = ... }
#      （TOML key 级别替换，精确匹配行首或空格后的 crate 名）
#   d) workspace members: "crates/carpai-foo" → "crates/carpai-foo"

find . -name "Cargo.toml" | while read f; do
    # 3a: 绝对路径引用 (workspace root)
    sed -i "s|\"crates/$OLD\"|\"crates/$NEW\"|g" "$f"
    # 3b: 相对路径引用 (同级 crate)
    sed -i "s|\"../$OLD\"|\"../$NEW\"|g" "$f"
    # 3c: 依赖名作为 TOML key（匹配 [dependencies] 下的 key）
    sed -i "s|^$OLD =|$NEW =|g" "$f"
    # 3d: feature 中的 dep: 引用
    sed -i "s|dep:$OLD|dep:$NEW|g" "$f"
done

echo "✓ $OLD → $NEW 完成"
```

#### 2.2 分批执行策略

| 批次 | 数量 | 内容 | 验证点 |
|------|------|------|--------|
| Batch A | 20 | 类型定义 crate（无内部依赖的叶子节点） | `cargo check` |
| Batch B | 15 | 基础功能 crate（单层依赖） | `cargo check` |
| Batch C | 12 | Provider + Agent 系列 | `cargo check` |
| Batch D | 20 | 工具链 + 其他功能 | `cargo check` |
| Batch E | 13 | TUI 系列（optional 依赖） | `cargo check --features cli` |

**每批执行完后立即 `cargo check`，通过再继续下一批。任何失败立即 `git diff` 定位遗漏引用。**

#### 2.3 完整 rename 清单

```
# Batch A: 类型定义叶子 crate（无内部 carpai 依赖）
jcode-code-value         → carpai-code-value
jcode-core-types         → carpai-core-types
carpai-runtime-types      → carpai-runtime-types
jcode-ui-types           → carpai-ui-types
jcode-ambient-types      → carpai-ambient-types
jcode-auth-types         → carpai-auth-types
jcode-background-types   → carpai-background-types
jcode-batch-types        → carpai-batch-types
jcode-config-types       → carpai-config-types
jcode-memory-types       → carpai-memory-types
jcode-message-types      → carpai-message-types
carpai-session-types      → carpai-session-types
jcode-task-types         → carpai-task-types
jcode-tool-types         → carpai-tool-types
jcode-side-panel-types   → carpai-side-panel-types
carpai-usage-types        → carpai-usage-types
jcode-selfdev-types      → carpai-selfdev-types
jcode-gateway-types      → carpai-gateway-types
jcode-types              → carpai-types
jcode-protocol           → carpai-protocol

# Batch B: 基础功能 crate
jcode-storage            → carpai-storage
jcode-lsp                → carpai-lsp
carpai-completion         → carpai-completion
jcode-skills             → carpai-skills
jcode-hooks              → carpai-hooks
jcode-sandbox            → carpai-sandbox
jcode-lock-manager       → carpai-lock-manager
jcode-compaction-core    → carpai-compaction-core
jcode-plan               → carpai-plan
jcode-swarm-core         → carpai-swarm-core
jcode-overnight-core     → carpai-overnight-core
jcode-import-core        → carpai-import-core
jcode-embedding          → carpai-embedding
jcode-pdf                → carpai-pdf
jcode-azure-auth         → carpai-azure-auth

# Batch C: Provider + Agent
jcode-provider-core      → carpai-provider-core
jcode-provider-metadata  → carpai-provider-metadata
jcode-provider-openai    → carpai-provider-openai
jcode-provider-openrouter→ carpai-provider-openrouter
jcode-provider-gemini    → carpai-provider-gemini
jcode-provider-qwen      → carpai-provider-qwen
carpai-agent-runtime      → carpai-agent-runtime
carpai-agent-advanced     → carpai-agent-advanced
jcode-tool-core          → carpai-tool-core
jcode-mcp-advanced       → carpai-mcp-advanced
jcode-cross-file-repair  → carpai-cross-file-repair
jcode-multi-file-edit    → carpai-multi-file-edit

# Batch D: 其他功能 + 底层引擎
jcode-notify-email       → carpai-notify-email
carpai-build-support      → carpai-build-support
carpai-build-engine       → carpai-build-engine
jcode-context-management → carpai-context-management
jcode-config-dynamic     → carpai-config-dynamic
jcode-defaults           → carpai-defaults
jcode-telemetry          → carpai-telemetry
jcode-ide-integration    → carpai-ide-integration
jcode-micro-ci           → carpai-micro-ci
jcode-ci-generator       → carpai-ci-generator
jcode-project-builder    → carpai-project-builder
carpai-session-persist    → carpai-session-persist
jcode-p2-features        → carpai-p2-features
jcode-mobile-core        → carpai-mobile-core
jcode-mobile-sim         → carpai-mobile-sim
carpai-desktop            → carpai-desktop
jcode-unified-scheduler  → carpai-unified-scheduler
jcode-cpu-inference      → carpai-cpu-inference
jcode-core               → carpai-engine-core   # ★ 冲突处理：见 Phase 3
jcode-llm                → carpai-llm
jcode-auth               → carpai-auth
jcode-node-agent         → carpai-node-agent
jcode-lora-train         → carpai-lora-train
jcode-distributed-inference → carpai-distributed-inference

# Batch E: TUI 系列
jcode-tui-core           → carpai-tui-core
jcode-tui-markdown       → carpai-tui-markdown
jcode-tui-messages       → carpai-tui-messages
jcode-tui-mermaid        → carpai-tui-mermaid
jcode-tui-render         → carpai-tui-render
jcode-tui-style          → carpai-tui-style
jcode-tui-account-picker → carpai-tui-account-picker
jcode-tui-session-picker → carpai-tui-session-picker
jcode-tui-tool-display   → carpai-tui-tool-display
jcode-tui-usage-overlay  → carpai-tui-usage-overlay
jcode-tui-workspace      → carpai-tui-workspace
jcode-update-core        → carpai-update-core
jcode-terminal-launch    → carpai-terminal-launch
```

---

### Phase 3: 冲突处理（5 分钟）

**问题**: `carpai-core` 想改名为 `carpai-core`，但 `crates/carpai-core/` 已存在（是业务逻辑层，不同于 carpai-core 的引擎层）。

**方案**: `carpai-core` → `carpai-engine-core`（在 Batch D 中已处理）

两个 crate 职责不同，保留不同名称：
- `carpai-core` (业务逻辑层，已存在)
- `carpai-engine-core` (引擎层，原 jcode-core)

---

### Phase 4: 根 Cargo.toml + 3 个入口 .rs 文件（10 分钟）

#### 4.1 根 Cargo.toml

```toml
[lib]
name = "carpai"

[[bin]]
name = "carpai"
path = "src/main.rs"

[[bin]]
name = "carpai-harness"
path = "src/bin/harness.rs"

[[bin]]
name = "carpai-grpc"
path = "src/bin/carpai-grpc.rs"

[[bin]]
name = "carpai-server"
path = "src/bin/carpai-server.rs"
```

#### 4.2 重命名 bin 文件 + 修改源码

```bash
# 1. 重命名 bin 源文件
mv src/bin/carpai-grpc.rs   src/bin/carpai-grpc.rs
mv src/bin/jcode-server.rs src/bin/carpai-server.rs
```

**`src/bin/carpai-grpc.rs` 修改**：
```
use jcode::grpc::GrpcServerBuilder → use carpai::grpc::GrpcServerBuilder
JCODE_GRPC_PORT                   → CARPAI_GRPC_PORT
JCODE_BIND_ADDR                   → CARPAI_BIND_ADDR
```

**`src/bin/carpai-server.rs` 修改**：
```
use jcode::{...}  → use carpai::{...}
JCODE_*           → CARPAI_*  (所有环境变量)
--bin jcode-server → --bin carpai-server
```

**`src/main.rs` 修改**：
```
jcode::run().await → carpai::run().await
```

#### 4.3 清理 features 残留

```bash
# 确认 features 中已无 carpai 引用
grep -n "carpai" Cargo.toml
# 预期无输出
```

#### 4.4 验证

```bash
cargo check --all-features
```

---

### Phase 5: README.md + Dockerfile + .env + .gitignore（15 分钟）

| 文件 | 修改内容 |
|------|----------|
| **README.md** | 标题 `# jcode` → `# CarpAI`；所有 `carpai` CLI 命令 → `carpai`；安装 URL → carpai 仓库；构建指令更新 |
| **Dockerfile** | `--bin jcode-server` → `--bin carpai-server`；`/app/jcode-server` → `/app/carpai-server` |
| **docker-compose.yml** | `/root/.jcode` → `/root/.carpai` |
| **.env.example** | `JCODE_GRPC_PORT` → `CARPAI_GRPC_PORT`；所有 `JCODE_*` → `CARPAI_*` |
| **.gitignore** | `/.jcode/generated-images/` → `/.carpai/generated-images/` |
| **docs/SERVER_ARCHITECTURE_V4.md** | `carpai-cpu-inference` → `carpai-cpu-inference`；`carpai-*` → `carpai-*`（7 处） |

---

### Phase 6: 脚本 + 运行时路径（10 分钟）

| 文件 | 修改内容 |
|------|----------|
| `scripts/install.sh` | CARPAI_HOME → CARPAI_HOME, `.jcode` → `.carpai`, 二进制名 carpai → carpai |
| `fix_remaining_errors.ps1` | `crates/jcode-unified-scheduler/` → `crates/carpai-unified-scheduler/` |
| `deploy/deploy_enterprise.sh` | `--package jcode-enterprise-server` → `--package carpai-enterprise-server` |
| `deploy/deploy_enterprise.bat` | 同上 |
| `.jcode/` 目录 | `mv .jcode .carpai` |

---

### Phase 7: 最终验证 + 清理（10 分钟）

```bash
# 1. 清理缓存
cargo clean

# 2. 全量编译
cargo check --all-features 2>&1 | tee check_final.log

# 3. 残留检测（预期：0 结果）
rg "carpai" --type rust --type toml -l | grep -v target | grep -v ".git/"
rg "JCODE" --type rust -l | grep -v target
rg "carpai" Dockerfile .env.example .gitignore docker-compose.yml

# 4. 对比基线
diff <(grep -c "error" check_baseline.log) <(grep -c "error" check_final.log)

# 5. 提交
git add -A
git commit -m "feat: unify naming - carpai → carpai (complete, zero breakage)"
```

---

## 四、残留检测 + 回滚

### 4.1 改名后残留检测清单

```bash
# 预期全部返回 0 结果：
rg "carpai" Cargo.toml                          # 根 Cargo.toml
rg "carpai" --type rust -l | grep -v target     # 所有 .rs 文件
rg "carpai" --type toml -l | grep -v target     # 所有子 Cargo.toml
rg "JCODE" -l | grep -v target | grep -v .git  # 环境变量前缀
rg "carpai" Dockerfile                          # Dockerfile
rg "carpai" .env.example                        # .env
rg "carpai" .gitignore                          # .gitignore
rg "carpai" README.md                           # README
```

**改名完成后，整个项目中只会在两个地方看到 `carpai`：**
1. Git 历史记录（commit messages、旧文件内容）—— 这是正常的，不应修改历史
2. `docs/NAMING_MIGRATION_PLAN.md`（本文件）—— 作为迁移记录存在

### 4.2 回滚

```bash
git checkout main   # 一键回到改名前的状态
```

---

## 五、总结

### 改名完成后，carpai 还会存在吗？

**不会。** 改名完成后，通过以下检测确认清零：

```
rg "carpai" --type rust --type toml -l    →  0 results  (源码 + Cargo.toml)
rg "JCODE" -l                            →  0 results  (环境变量)
rg "carpai" Dockerfile README.md .env.example .gitignore  →  0 results
```

**全项目唯一保留 `carpai` 的地方是 Git 历史**（commit messages、历史文件内容），这是故意不修改的——重写历史是大忌。

### 完整变更清单

| Phase | 内容 | 时间 |
|-------|------|------|
| 0 | Git 准备 + 基线 | 3 min |
| 1 | AGENTS.md + authors | 3 min |
| 2 | 85 个 crate 批量重命名（5 批） | 60 min |
| 3 | jcode-core 冲突处理 | 5 min |
| 4 | 根 Cargo.toml + 3 个 bin .rs 文件 | 10 min |
| 5 | README + Dockerfile + .env + .gitignore + docs | 15 min |
| 6 | 脚本 + 运行时路径 | 10 min |
| 7 | 最终验证 | 10 min |
| **总计** | | **~2 小时** |

### 核心保证

```
零断裂 = 每步原子操作 + cargo check 验证 + git 即时回滚
```

改名是纯机械操作，风险可控。现在就差一个执行决策。
