# CarpAI 防坑指南 — 已知 Rust 陷阱及预防

> v1.0 编译过程中发现的问题及预防方案

---

## 1. `const` + `String`/`Vec` → `&'static` 引用失败

**症状**: `E0515: cannot return value referencing temporary value`
**根因**: Rust `const` 不分配固定内存地址，`&'static` 需要 `static`

**预防**:
```rust
// ❌ 错误: const 和 &'static 引用不能混用
pub const ITEM: Foo = Foo { name: "x".into(), ... };
pub fn get_all() -> Vec<&'static Foo> { vec![&ITEM] }

// ✅ 正确方案 A: 用 static + lazy-init
pub static ITEM: Foo = Foo { id: String::new(), ... };
pub fn init_items() { /* 运行时填 String 字段 */ }

// ✅ 正确方案 B: 返回 owned (最简单)
pub fn get_all() -> Vec<Foo> { vec![ITEM.clone()] }
```

**检查**: 项目编译后 `cargo check` 自动拦截。当前已修复 `plans.rs`。

---

## 2. workspace 依赖缺 `optional = true` 导致 `dep:` 失效

**症状**: `feature includes dep:crate but crate is not listed as dependency`
**根因**: workspace deps 中 `optional = true` 移除后，`dep:` 前缀无法工作

**预防**: 删除 workspace dep 的 `optional = true` 前，检查所有 `dep:xxx` 引用。
已修复: `utoipa-swagger-ui`

---

## 3. 缺失 workspace dependencies

**症状**: `dependency.xxx was not found in workspace.dependencies`
**根因**: 新 crate 引用了未在 workspace 注册的依赖

**预防**: 新增 crate 时先检查 `[workspace.dependencies]`。当前已补充:
- `sqlx` (billing db)
- `prost` + `tonic` + `tonic-build` (grpc-client)
- `async-stripe` (billing, 后移到 v1.1)

---

## 4. protoc 未安装

**症状**: `Could not find protoc`
**根因**: Windows/Linux 需要单独安装 protobuf 编译器

**安装**:
```bash
# Windows: https://github.com/protocolbuffers/protobuf/releases → protoc-29-win64.zip
# Linux: apt install protobuf-compiler 或 brew install protobuf
export PROTOC=/path/to/protoc
```
