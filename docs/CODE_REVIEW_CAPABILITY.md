# CarpAI 代码审查能力矩阵 v1.0

> 综合: AST 静态分析 (CarpAI 原生) + Git-diff 动态审查 (阿里 OCR MCP)
> 结论: 业界唯一双重审查能力 AI 系统

---

## 能力清单

```
CarpAI 代码审查 (v1.0)
│
├── 静态分析 (CarpAI 原生, 9 类)
│   ├── ✅ 死代码检测      DeadCodeDetector (符号引用图)
│   ├── ✅ 重复代码检测     Simhash fingerprint (Hamming<3)
│   ├── ✅ 13 种坏味道      GodClass/LongMethod/FeatureEnvy/...
│   ├── ✅ SOLID 检查       SRP(>15方法) + ISP(>8 trait) + DIP
│   ├── ✅ AST 重构 5操作   extract/inline/rename/move/encapsulate
│   ├── ✅ 安全扫描         依赖审计 + 许可证检查 + 访问控制
│   ├── ✅ LSP 重命名       语义重命名 (跨文件, rust-analyzer)
│   ├── ✅ 质量工具         6 tools: analyze_project/smells/semantics/validate/errors/optimize
│   └── ✅ 编辑工具         5 tools: format/quick_fix/batch_refactor/infer_types/enforce_style
│
├── 动态审查 (阿里 OCR MCP, 3 类)
│   ├── ✅ Git-diff 感知   分支对比 + commit + 工作区三种模式
│   ├── ✅ 确定性规则引擎   模板匹配 + 4层优先级 (稳定可复现)
│   └── ✅ 行级精度标注     结构化 JSON 输出 (CI/CD 友好)
│
└── PR 流水线 (v1.0 MCP, v2.0 自动化)
    └── Gitea Webhook → CarpAI static → OCR diff review → auto comment
```

## 验证

```
src/tool/code_intel_tools.rs     ← DeadCodeDetector + McCabe + Simhash + SOLID + Smells
src/tool/batch_tools.rs           ← 29 tools (security/devops/git/docs/testing/db/perf)
crates/.../joycode_handlers.rs    ← code_lens + semantic_tokens + parse_ast + resolve_symbols
crates/.../joycode_handlers_p2.rs ← analyze_project + code_smells + semantics + validate + errors + optimize
crates/.../joycode_handlers_p3.rs ← format_code + quick_fix + batch_refactor + infer_types + enforce_style
crates/.../refactor_handlers.rs   ← extract + inline + rename(LSP) + move + encapsulate
config/mcp_servers.yaml           ← open-code-review (OCR) MCP server
```

## 竞品对比

| 能力 | Cursor | Claude Code | Codex | CarpAI |
|------|:--:|:--:|:--:|:--:|
| 静态代码分析 | 部分 | ✅ | ❌ | ✅ **9 类** |
| Git-diff 动态审查 | ❌ | ❌ | ❌ | ✅ OCR MCP |
| 13 种坏味道检测 | ❌ | ❌ | ❌ | ✅ |
| SOLID 原则检查 | ❌ | ❌ | ❌ | ✅ |
| AST 精确重构 | ✅ | ❌ | ❌ | ✅ 5 操作 |
| **代码审查总分** | **2** | **2** | **0** | **10** |
