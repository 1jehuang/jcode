# CarpAI 构建修复 PRD

> 产品经理：许清楚 | 日期：2025-07-01 | 版本：v1.0

---

## 1. 产品目标与修复范围

### 目标

| # | 目标 | 衡量标准 |
|---|------|----------|
| G1 | 消除 Cargo.lock 循环依赖，恢复全量 workspace 可构建 | `cargo check --workspace` 无 E0583/E0432/E0433 类错误 |
| G2 | 完成 jcode_* → carpai_* 全量重命名 | `rg "jcode_" crates/` 零命中 |
| G3 | 清零 compile errors（~243 → 0） | `cargo check 2>&1 \| grep "^error" \| wc -l` → 0 |
| G4 | 清零 compile warnings（~18 → 0） | `cargo check 2>&1 \| grep "^warning" \| wc -l` → 0 |
| G5 | Git 仓库完整性恢复 | `git fsck --lost-found` 零 dangling object |

### 修复范围

| 范围 | 包含 | 不包含 |
|------|------|--------|
| 构建系统 | Cargo.toml 依赖去环、workspace 成员修正、Cargo.lock 重新生成 | 新增 crate / 架构重构 |
| 代码层 | 模块声明修复、路径重命名、CFG 门控修正、死代码清理 | 业务逻辑变更、新增功能 |
| Git | 丢失提交恢复、stash 应用 | 历史重写 / rebase |

---

## 2. 用户故事

| # | 用户故事 | 验收条件 |
|---|----------|----------|
| US1 | 作为 **CarpAI 开发者**，我需要 `cargo build --workspace` 成功通过，以便我能进行本地开发和调试 | 全量 workspace 构建 0 error |
| US2 | 作为 **新加入贡献者**，我需要清晰的模块命名（carpai_*），以便我能快速理解代码结构 | 无 jcode_ 残留前缀 |
| US3 | 作为 **CI/CD 维护者**，我需要 `cargo check` 零 warning 通过，以便 CI 流水线可以设置 `-D warnings` | 零 warning |
| US4 | 作为 **版本发布者**，我需要 Git 仓库完整无缺，以便从任意历史提交可重建产物 | `git fsck` 通过 |
| US5 | 作为 **模块作者**，我需要 Cargo.lock 无循环依赖，以便单个 crate 可以独立 `cargo check -p <crate>` | 每个 workspace 成员可独立 check |

---

## 3. 需求池

### P0 — 阻塞构建，必须立即修复

| ID | 需求 | 影响范围 | 预估数量 | 修复策略 |
|----|------|----------|----------|----------|
| P0-1 | **消解 Cargo.lock 循环依赖** (carpai-core ↔ carpai-memory-types) | Cargo.lock / 根 Cargo.toml | 1 环 | 删除 Cargo.lock → 逐个 crate check → 修正 deps → `cargo update` 重新生成 |
| P0-2 | **修复缺失模块文件** (E0583: file not found for module) | 各 crate src/ | ~82 个 | 创建缺失的 .rs 文件或修正 mod 声明路径 |
| P0-3 | **完成 jcode_* → carpai_* 全量重命名** | 各 crate src/ | ~100 处 | 批量 sed + 逐文件验证 |
| P0-4 | **修复 CFG 门控导入错误** | 根 src/ + 各 crate | ~25 个 | 检查 `#[cfg(feature = "...")]` 对应的 `use` 语句/Cargo.toml 依赖是否正确 |
| P0-5 | **修复内部路径错误** | 各 crate | ~20 个 | 修正 `crate::` / `super::` / `use` 路径 |
| P0-6 | **消解重复模块声明** (E0761) | 1 个 crate | 1 个 | 删除重复的 `pub mod` 或文件，保留其一 |
| P0-7 | **补齐缺失的环境变量** | 根 src/ + 构建脚本 | 17 个 | 添加 `.env.example` 或默认值 fallback |

### P1 — 应尽快修复，影响代码质量

| ID | 需求 | 影响范围 | 预估数量 | 修复策略 |
|----|------|----------|----------|----------|
| P1-1 | **清除 carpai-core warnings** (unused fields, dead code) | carpai-core | 16 个 | 激活使用 / `#[allow(dead_code)]` + 注释 / 删除 |
| P1-2 | **清除 carpai-unified-scheduler warnings** | unified-scheduler | 2 个 | 同上 |
| P1-3 | **修复 root crate edition = "2024" 兼容性** | 根 Cargo.toml + 所有 crate | ~未知 | `edition = "2021"` 统一（Rust 2024 未稳定） |

### P2 — 锦上添花，非阻塞

| ID | 需求 | 影响范围 | 预估数量 | 修复策略 |
|----|------|----------|----------|----------|
| P2-1 | **Git 丢失提交 & 对象恢复** | .git/ | 5 commits + 93 objects | `git reflog` + `git fsck --lost-found` |
| P2-2 | **Git stash 应用或丢弃** | .git/ | 3 个 stash | `git stash list` → 逐个 apply 或 drop |
| P2-3 | **CI 脚本添加 `-D warnings`** | CI 配置 | 1 个 | 在 CI pipeline 中开启 warning-as-error |
| P2-4 | **补充 .env.example 文件** | 项目根目录 | 1 个 | 列出所有必需环境变量及默认值 |

---

## 4. 验收标准

### 硬性门槛（全部满足才算完成）

```
☐ cargo check --workspace → exit code 0, 0 errors
☐ cargo check --workspace → 0 warnings
☐ rg "jcode_" crates/ → 0 matches
☐ cargo check -p carpai-core → exit code 0
☐ cargo check -p carpai-memory-types → exit code 0
☐ git fsck --lost-found → no dangling objects (或全部已恢复)
☐ git stash list → 0 (或全部已 apply)
```

### 软性指标

- 单个 crate `cargo check -p <crate>` 均可通过
- 无未使用的 module 声明（`dead mod`）
- `Cargo.lock` 中无 workspace 内部循环引用
- 所有 P0 项必须关闭，P1 项至少完成 80%

---

## 5. 待确认问题

| # | 问题 | 影响 |
|---|------|------|
| Q1 | carpai-core 的 Cargo.toml 只声明依赖 `carpai-internal`，但 Cargo.lock 中它依赖 8+ 个 workspace crate — 循环依赖是否来自 Cargo.lock 不同步？还是 carpai-core Cargo.toml 有隐藏依赖？ | P0-1 修复方向取决于根因 |
| Q2 | jcode_* 前缀的历史来源？是否整个 crate 名为 `jcode-*` 的都已统一重命名为 `carpai-*`？ | 决定重命名范围是否需要包含 Cargo.toml 的 `[package] name` |
| Q3 | 缺失的 82 个模块文件是"应存在但被误删"，还是"模块声明了但文件尚未创建"？ | 若为后者，可能需要确认模块内容规格 |
| Q4 | edition = "2024" 在 workspace.package 中声明，但某些 crate 已修复为 "2021" — 统一策略是什么？全 workspace 回退到 2021，还是逐个 crate 处理？ | 影响 ~97 个 crate 的 edition 字段 |
| Q5 | 17 个缺失环境变量 — 是否有非敏感默认值可以直接写死在代码中，减少环境变量依赖？ | 影响 P0-7 修复复杂度 |
| Q6 | Git 丢失的 5 个提交是否包含关键代码？是否可以接受永久丢失（仅恢复对象文件）？ | 若含关键代码，需优先恢复 |

---

## 附录 A：修复优先级矩阵

```
                    影响面大
                        │
         P0-1 (循环依赖) │  P0-2 (缺失模块)
         P0-3 (重命名)   │  P0-7 (环境变量)
                        │
    ───────────────────┼───────────────────
     修复成本低         │          修复成本高
                        │
         P1-1 (warnings)│  P2-1 (git 恢复)
         P1-2 (warnings)│  P2-2 (stash)
         P0-4 (CFG门控) │
                        │
                    影响面小
```

## 附录 B：推荐修复顺序

```
Phase 1: 地基 (顺序执行)
  1. P0-1 循环依赖消解 → 删除并重建 Cargo.lock
  2. P0-7 补齐环境变量 → 根 crate 可解析

Phase 2: 并行修复 (按 5 层模型)
  L1 配置层: P0-6 重复模块, P1-3 edition 统一
  L2 结构层: P0-2 缺失模块, P0-4 CFG 门控
  L3 接口层: P0-5 路径错误
  L4 语法层: P0-3 jcode_* 重命名
  L5 质量层: P1-1, P1-2 warnings 清零

Phase 3: 收尾
  P2-1, P2-2 Git 恢复
  P2-3, P2-4 CI + 环境文档
```
