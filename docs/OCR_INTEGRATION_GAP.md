# CarpAI vs Alibaba Open Code Review — 能力对比与集成

> OCR: 阿里内部 2年验证，数万开发者，百万级缺陷识别，2026.5 开源

---

## 能力对比

| 维度 | OCR | CarpAI (现有) | 差距 |
|------|:--:|:--:|:--:|
| **Git diff 感知** | ✅ 核心能力 | ❌ | 🔴 缺失 |
| **行级精度标注** | ✅ | ❌ | 🔴 缺失 |
| **确定性规则引擎** | ✅ 模板匹配 | ❌ | 🔴 缺失 |
| **Sub-agent 分治** | ✅ 大变更拆分 | ❌ | 🔴 缺失 |
| **CI/CD JSON 输出** | ✅ GitHub/GitLab | ❌ | 🔴 缺失 |
| **死代码检测** | ❌ | ✅ 符号图 | 🟢 领先 |
| **重复代码 (Simhash)** | ❌ | ✅ Hamming<3 | 🟢 领先 |
| **13 种坏味道** | ❌ | ✅ | 🟢 领先 |
| **SOLID 检查** | ❌ | ✅ SRP+ISP+DIP | 🟢 领先 |
| **AST 重构** | ❌ | ✅ 5 操作 | 🟢 领先 |
| **MCP 协议** | ❌ | ✅ 19 服务器 | 🟢 领先 |

> **结论**: CarpAI 静态分析全面领先，但缺少 OCR 的 Git-diff 感知和 CI/CD 审查流水线。

---

## 集成方案

### 方案 A: MCP 包装 (推荐)

OCR 是 CLI 工具，通过 MCP 快速接入：

```yaml
# config/mcp_servers.yaml
  open-code-review:
    command: npx
    args: ["@alibaba-group/open-code-review", "review", "--format", "json"]
    env:
      OCR_MODEL: ${OCR_MODEL:-deepseek-coder}
      OCR_API_KEY: ${AI_API_KEY}
    enabled: true
    description: "Alibaba OCR — deterministic + LLM hybrid code review"
```

### 方案 B: 架构吸收 (深度)

将 OCR 的核心模式移植到 CarpAI 的 review 工具中：
- Git-diff 感知 → `review.rs` 扩展
- 确定性规则 → `carpai-review-rules/` 新 crate
- Sub-agent 分治 → ExperimentLoop 复用

---

## CarpAI v2.0 能力矩阵 (集成后)

```
代码审查全链路:
  CarpAI 静态分析 (死代码/重复/坏味道/SOLID)  ← 独有
  +
  OCR Git-diff 感知 + 行级标注                  ← 本次集成
  +
  SonarQube 多语言质量门禁                      ← v2.0
  =
  三位一体代码审查 = 业界最强
```

## 行动

- [ ] 添加 OCR MCP 配置 (5 分钟)
- [ ] 在 PR 流程中串联: Gitea Webhook → CarpAI → OCR review → 自动评论
- [ ] 评估是否深度吸收 OCR 架构到 `carpai-review-engine` crate
