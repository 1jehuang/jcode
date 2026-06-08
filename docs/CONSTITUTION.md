# CarpAI 编程宪法 v1.0

> 所有代码贡献必须遵守。违反者 CI 自动拒绝。

---

## 一、不可妥协原则 (5条)

| # | 原则 | 违反后果 |
|---|------|---------|
| 1 | **零 `unwrap()` / `expect()` 在生产路径** | CI 拒绝 |
| 2 | **所有 `unsafe` 必须注释安全依据** | CI 拒绝 |
| 3 | **match 必须穷举** — `if let` 仅在不关心其他分支时使用 | 警告 |
| 4 | **枚举优于字符串** — 状态/类别/错误码必须用 enum | 警告 |
| 5 | **Schema 先行** — 字段变更从结构体定义向外传播 | PR 检查失败 |

## 二、代码质量基线

| 指标 | 阈值 | 工具 |
|------|:--:|------|
| 编译 Warning | **0** | `cargo check` |
| Clippy Warning | **0** | `cargo clippy -- -D warnings` |
| 代码格式化 | 100% | `cargo fmt --check` |
| 测试通过率 | **100%** | `cargo test` |
| 圈复杂度 | ≤ 10 | McCabe (code_intel_tools.rs) |
| 死代码 | 0 | DeadCodeDetector |
| 代码坏味道 | 0 | 13种模式检测 |
| 单文件行数 | ≤ 1200 | 人工审查 |

## 三、提交规范

```
格式: type: description

type: feat|fix|docs|test|refactor|perf|chore

示例:
  feat: multi-client-kv-cache
  fix: utoipa-swagger-ui-optional-workspace-error
  docs: production-readiness-final-assessment
```

## 四、PR 审查清单

- [ ] `cargo check --workspace` 零错误
- [ ] `cargo clippy --workspace -- -D warnings` 干净
- [ ] `cargo fmt --all -- --check` 通过
- [ ] 新增代码有测试覆盖
- [ ] 公共 API 有文档注释
- [ ] 无 `unwrap()` / `expect()` (生产路径)

## 五、安全底线

| 规则 | 说明 |
|------|------|
| 禁止硬编码秘钥 | JWT/API Key 必须从环境变量读取 |
| 生产模式强制 | release 模式下 `CARPAI_JWT_SECRET` 为空则 panic |
| SQL 注入防护 | 使用参数化查询 |
| 输入校验 | 所有外部输入必须校验长度/格式 |

## 六、性能承诺

| 指标 | v1.0 目标 |
|------|:--:|
| TTFT (Time to First Token) | <400ms |
| Token 效率 | <40K tokens/文件 |
| KV Cache 命中率 | >95% |
| 增量索引延迟 | <50ms/文件 |
| 50万行全量索引 | <10s |
