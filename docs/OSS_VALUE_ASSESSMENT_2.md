# 4 OSS 项目价值评估 — 代码识别/重构/迁移/缓存/Token 优化

---

## 一、LG-token-saver — Token 节省 87%（实测 6 月）

| 规则 | 级别 | 节省 | CarpAI 移植价值 |
|------|:--:|:--:|------|
| SubAgent 隔离 | Input | 60% | ✅ Experiment Loop 已有子代理模式 |
| Grep 优先 | Input | — | ✅ AgentGrep 工具已实现 |
| 批量并行 | Input | — | ✅ FuturesUnordered 已实现 |
| 去重 Dedup | Input | — | ⚠️ 需添加已读文件追踪 |
| Bash 输出过滤 (tail -5) | Output | 75% | ⚠️ Bash 工具需添加 tail 默认 |
| 简洁回复 Caveman | Output | — | ⚠️ System prompt 需注入 |
| 读后压缩 | Context | 35% | ✅ compaction-core 已有 |
| 子代理输出 ≤200 词 | Context | — | ⚠️ 需在 Subagent 添加限制 |

**结论: P0 移植 — 3 条规则可立即生效，预估节省 40-60% Token**

---

## 二、headroom — AST 感知压缩 + KV Cache 对齐

| 组件 | 功能 | CarpAI 移植价值 |
|------|------|------|
| CodeCompressor | AST 感知代码压缩 (6语言) | ✅ 已有 tree-sitter，加压缩层 |
| CacheAligner | 稳定前缀对齐 KV Cache | ✅ PrefixStabilityManager 已实现 |
| SmartCrusher | JSON 智能压缩 | ⚠️ JSON 输出可用 |
| Proxy 模式 | 零侵入部署 | ✅ MCP Server 模式接入 |

**结论: P0 — CodeCompressor + CacheAligner 组合提升缓存命中率 20%+**

---

## 三、Paper2Any — 代码→架构图→迁移文档

| 能力 | CarpAI 移植价值 |
|------|------|
| Paper2Figure | 代码库→架构图 (模型架构/技术路线) |
| Document→Structure | 重构项目→迁移文档自动生成 |
| DataFlow-Agent | 多 Agent 工作流编排参考 |
| PDF/Image→Structure | 遗留系统文档→结构化理解 |

**结论: P1 — 代码库→架构图改善代码识别能力**

---

## 四、Rowboat — 本地知识图谱 + 长期记忆

| 能力 | CarpAI 移植价值 |
|------|------|
| Markdown 知识图谱 | 代码库结构自动建模 |
| 双向链接 | 模块依赖关系可视化 |
| 长期上下文 | 跨 Session 复用分析结果 |
| MCP 集成 | 已有 13 MCP 服务器 |

**结论: P2 — 知识图谱可提升代码迁移理解深度**
