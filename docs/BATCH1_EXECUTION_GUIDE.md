# Batch 1 执行手册：死代码清理 + 基础设施搬迁

> **版本**: v4.1.1 | **批次**: Batch 1 | **优先级**: 🔴 最高
> **预估时间**: 1 天 | **负责小组**: Group A (Core团队)
> **依赖**: 无 (第一个执行的批次)

---

## 📋 执行前检查清单

### ✅ 环境准备
- [ ] `cargo check --workspace` 通过 (0 error)
- [ ] Git 工作区干净 (无未提交更改)
- [ ] 已创建 Pre-Batch1 Snapshot:
  ```bash
  ./scripts/pre_batch_snapshot.sh batch1
  ```

### 📦 需要的工具
- [x] Git (用于 git mv)
- [x] Cargo (Rust 包管理器)
- [x] 编辑器 (VSCode + rust-analyzer 推荐)

---

## 🎯 Batch 1 任务分解

### Task 1.1: 死代码清理 (~30 分钟)

**目标**: 删除 `src/lib.rs` 中声明但**文件不存在**的模块

#### 步骤 1: 识别死代码

运行以下命令生成死代码清单：

```powershell
# PowerShell (Windows)
$dead_modules = @(
    "video_export",      # ❌ 文件不存在
    "update",            # ❌ 文件不存在 (已在v4.0删除)
    "permission_rules",   # ❌ 文件不存在
    "compaction_tests",  # ❌ 仅测试文件
)

foreach ($mod in $dead_modules) {
    $file = "src\$mod.rs"
    if (-not (Test-Path $file)) {
        Write-Host "❌ Dead module found: $mod (file missing)"
        # 记录到待删除列表
    }
}
```

**预期结果** (基于 v4.1 §三 实际死代码清单):

| 模块名 | 处置 | 原因 |
|--------|------|------|
| `video_export` | **删除声明** | 文件不存在 |
| `update` | **删除声明** | 已在v4.0移除, 功能被build.rs替代 |
| `permission_rules` | **删除声明** | 文件不存在 |
| `compaction_tests` | **删除声明** | 测试文件, 不应在lib.rs声明 |

#### 步骤 2: 编辑 src/lib.rs

**当前状态** (第 16-21 行):
```rust
// ===== Core Foundation (always included) =====
pub mod core;
pub mod id;
pub mod update;              // ← 删除此行
pub mod utils;
pub use utils as util;
pub mod video_export;         // ← 删除此行
```

**修改后**:
```rust
// ===== Core Foundation (always included) =====
pub mod core;
pub mod id;
// NOTE: update module removed (replaced by build.rs)
// NOTE: video_export removed (file not found)
pub mod utils;
pub use utils as util;
```

#### 步骤 3: 验证

```bash
# 编译检查 (应该仍然通过)
cargo check --workspace

# 如果有错误, 说明某个"死代码"其实还被引用
# → 暂时保留该模块, 标记为 TODO
```

---

### Task 1.2: 基础设施模块搬迁 (~4 小时)

**目标**: 将 5 个基础模块从 `src/` 搬迁到 `crates/carpai-core/src/`

#### 搬迁列表

| # | 源文件 | 目标路径 | 行数估计 | 复杂度 |
|---|--------|---------|---------|--------|
| 1 | `src/config.rs` | `crates/carpai-core/src/config.rs` | ~300 | 🟡 中 |
| 2 | `src/core/` | `crates/carpai-core/src/platform/` | ~200 | 🟢 低 |
| 3 | `src/utils/mod.rs` | `crates/carpai-core/src/utils.rs` | ~150 | 🟢 低 |
| 4 | `src/id.rs` | `crates/carpai-core/src/id.rs` | ~50 | 🟢 低 |
| 5 | `src/safety.rs` | `crates/carpai-core/src/safety.rs` | ~100 | 🟢 低 |

**总计**: ~800 行代码, 预估 **4 小时** (含测试)

---

#### 详细步骤

##### Step 1: 创建目标目录结构

```bash
# 在 carpai-core 中创建目录
mkdir -p crates/carpai-core/src/platform  # 用于 src/core/
```

##### Step 2: 搬移文件 (使用 git mv 保留历史)

```bash
# 1. 搬迁 config.rs
git mv src/config.rs crates/carpai-core/src/config.rs

# 2. 搬迁 core/ 目录 (重命名为 platform/)
git mv src/core/mod.rs crates/carpai-core/src/platform/mod.rs
git mv src/core/error.rs crates/carpai-core/src/platform/error.rs
git mv src/core/id.rs crates/carpai-core/src/platform/id.rs  # ⚠️ 可能与根目录id.rs冲突!
git mv src/core/platform.rs crates/carpai-core/src/platform/traits.rs
git mv src/core/types.rs crates/carpai-core/src/platform/types.rs
git mv src/core/util.rs crates/carpai-core/src/platform/util.rs
git mv src/core/traits.rs crates/carpai-core/src/platform/core_traits.rs

# 3. 搬迁 utils/
git mv src/utils/mod.rs crates/carpai-core/src/utils.rs

# 4. 搬迁 id.rs (根目录)
git mv src/id.rs crates/carpai-core/src/id.rs

# 5. 搬迁 safety.rs
git mv src/safety.rs crates/carpai-core/src/safety.rs
```

⚠️ **注意**: 
- `src/core/id.rs` 和 `src/id.rs` 可能重复，需合并或去重
- 如果 `carpai-core/src/` 下已有同名文件，使用 **diff+merge** 而非直接覆盖

##### Step 3: 更新模块内部 import 路径

**示例** (config.rs):

**搬迁前** (`src/config.rs`):
```rust
use crate::core::types::ConfigValue;
use crate::utils::load_toml_file;
use crate::id::generate_uuid;
```

**搬迁后** (`crates/carpai-core/src/config.rs`):
```rust
// 方案 A: 使用 super (推荐, 同 crate 内)
use super::platform::types::ConfigValue;
use super::utils::load_toml_file;
use super::id::generate_uuid;

// 或方案 B: 使用 crate 绝对路径
use crate::platform::types::ConfigValue;
use crate::utils::load_toml_file;
use crate::id::generate_uuid;
```

##### Step 4: 更新 src/lib.rs (添加 re-export)

**修改位置**: 在死代码清理后的区域

**添加内容**:
```rust
// ===== Re-exports from carpai-core (after migration) =====
// These modules now live in crates/carpai-core/src/
// We re-export them here for backward compatibility during transition

pub use carpai_core::config;
pub use carpai_core::platform as core;  // renamed from core/
pub use carpai_core::utils;
pub use carpai_core::id;
pub use carpai_core::safety;

// Keep old paths working temporarily (remove in Batch 11)
#[allow(deprecated)]
pub mod config {
    pub use carpai_core::config::*;
}
```

##### Step 5: 编译验证

```bash
# 1. 检查 carpai-core 是否编译通过
cargo check -p carpai-core

# 2. 检查全 workspace (确保 re-export 正确)
cargo check --workspace

# 3. 运行 clippy (新要求!)
cargo clippy -p carpai-core

# 4. 运行测试
cargo test -p carpai-core
```

**如果编译失败**:
```bash
# 常见错误及修复:

# 错误 E0432: cannot find module `crate::xxx`
# → 修复: 更新 import 路径 (Step 3)

# 错误 E0277: trait bound not satisfied
# → 修复: 添加缺失的 trait 导入

# 错误 E0599: no method named `xxx`
# → 修复: 方法可能需要 fully qualified path
```

---

### Task 1.3: 创建 Post-Migration Tag (~15 分钟)

```bash
# 运行完整的验证脚本
./scripts/post_batch_verify.sh batch1 carpai-core

# 该脚本会自动:
# ✅ 运行 cargo check/clippy/test
# ✅ 生成验证报告
# ✅ 创建 post-batch1-YYYYMMDD tag
# ✅ 推送到远程仓库
```

---

## 📊 预期产出物

### 文件变更统计
```
 M  src/lib.rs                     # 删除死代码 + 添加 re-export
 D  src/config.rs                  # moved → carpai-core
 D  src/core/*                      # moved → carpai-core/platform/
 D  src/utils/mod.rs               # moved → carpai-core
 D  src/id.rs                      # moved → carpai-core
 D  src/safety.rs                  # moved → carpai-core
?? crates/carpai-core/src/config.rs   # new location
?? crates/carpai-core/src/platform/*   # new location
?? crates/carpai-core/src/utils.rs    # new location
?? crates/carpai-core/src/id.rs       # new location
?? crates/carpai-core/src/safety.rs   # new location
```

### Git Commit Message

```bash
git add -A
git commit -m "refactor(batch1): cleanup dead code + move infrastructure to carpai-core

Batch 1 of 7 (v4.1.1 architecture refactor):

Changes:
- Remove dead code declarations (video_export, update, permission_rules)
- Move 5 base modules to carpai-core:
  * config.rs → carpai-core/src/config.rs
  * core/ → carpai-core/src/platform/ (renamed)
  * utils/mod.rs → carpai-core/src/utils.rs
  * id.rs → carpai-core/src/id.rs
  * safety.rs → carpai-core/src/safety.rs
- Add backward-compatible re-exports in src/lib.rs

Verification:
- cargo check -p carpai-core: ✅ 0 errors
- cargo clippy -p carpai-core: ✅ 0 warnings
- cargo test -p carpai-core: ✅ all tests pass

Pre-tag: pre-batch1-YYYYMMDD
Post-tag: post-batch1-YYYYMMDD

Next: Batch 2 (error handling + performance modules)
"
```

---

## ⚠️ 常见问题 FAQ

### Q1: 如果搬迁后发现某个模块还有外部引用怎么办?

**A**: 不要 panic! 这就是为什么我们有 **re-export 层**:

```rust
// src/lib.rs 中的 re-export 可以暂时保留
// 直到所有引用方都更新为新路径
pub use carpai_core::config;
```

在后续 Batch (特别是 Batch 11) 时统一清理。

### Q2: carpai-core 已经有部分这些文件怎么办?

**A**: 使用 diff+merge 策略 (详见 v4.1 §2.2):

```bash
# 对比两个版本
diff src/config.rs crates/carpai-core/src/config.rs

# 合并差异 (取两者优点)
# 通常 carpai-core 版本更完整, 但 src/ 可能有最新 bugfix
```

### Q3: 搬迁过程中编译错误太多怎么办?

**A**: 采用**增量搬迁策略**:

```bash
# 不要一次搬迁所有 5 个模块!
# 改为每次只搬 1-2 个:

# Increment 1: 只搬 config.rs
git mv src/config.rs crates/carpai-core/src/config.rs
cargo check -p carpai-core  # 验证
git commit -m "wip: batch1 - move config"

# Increment 2: 只搬 core/
git mv src/core/* crates/carpai-core/src/platform/
cargo check -p carpai-core  # 验证
git commit -m "wip: batch1 - move core/"

# ... 最后 squash 成一个 commit
git rebase -i HEAD~5  # 合并 WIP commits
```

---

## 🎯 完成标准 (Exit Criteria)

当满足以下所有条件时, Batch 1才算完成:

- [ ] `src/lib.rs` 删除了 ≥ 3 个死代码声明
- [ ] 5 个基础设施模块全部搬迁到 `crates/carpai-core/src/`
- [ ] `cargo check -p carpai-core`: **0 error**
- [ ] `cargo clippy -p carpai-core`: **0 warnings**
- [ ] `cargo test -p carpai-core`: **0 failures** (vs baseline)
- [ ] Pre-tag 和 Post-tag 都已创建并推送到远程
- [ ] `.migration-log/batch1.log` 已填写完整
- [ ] 小组内 code review 通过 (至少 1 人 review)

---

## 📞 需要帮助?

如果在执行过程中遇到阻塞问题:

1. **查看日志**: `.migration-log/batch1.log`
2. **回滚到安全点**: `git reset --hard pre-batch1-*`
3. **联系架构师**: 提供 `cargo check`的错误输出

---

**祝好运! 🚀 Batch 1 是最简单的一步, 后面的挑战会更大, 但你们已经准备好了!**

> **相关文档**:
> - [SERVER_ARCHITECTURE_V4.md](../docs/SERVER_ARCHITECTURE_V4.md) (完整计划)
> - [AGENTS.md](../AGENTS.md) (开发规范)
> - scripts/pre_batch_snapshot.sh (回滚工具)
> - scripts/post_batch_verify.sh (验证工具)
