# Sirchmunk 集成评估

> 来源: ModelScope (modelscope/sirchmunk)
> 特性: 无向量数据库的实时智能搜索引擎, MCP 原生支持

---

## 核心能力

| 特性 | 说明 | 对 CarpAI 价值 |
|------|------|:--:|
| **无向量数据库** | 直接在原始文件上搜索，无需预索引 | 省去 RAG 的预处理成本 |
| **MCP Server** | 内建 MCP 协议，AI 助手可直接调用 | 插入 CarpAI MCP 生态 |
| **蒙特卡洛采样** | 大文件智能采样，避免全量扫描 | 50万行代码搜索 < 500ms |
| **自进化知识库** | 搜索结果结构化缓存，增量更新 | 替代传统 RAG 的静态 embeding |
| **实时搜索** | 不需要预计算 embedding | 代码变更后立即可搜 |

---

## CarpAI 集成方案

### 1. MCP 直连 (5 分钟集成)

Sirchmunk 自带 MCP Server，直接加入 `mcp_servers.yaml`：

```yaml
  sirchmunk:
    command: python
    args: ["-m", "sirchmunk.mcp.server"]
    env:
      SIRCHMUNK_DATA_DIR: ${CARPAI_DATA_DIR:-~/.carpai}/sirchmunk
      SIRCHMUNK_MAX_DEPTH: "5"
    enabled: true
    description: "Embedding-free codebase search — raw + realtime"
```

### 2. 替代 RAG 预处理

```
传统 RAG (当前):
  codebase → chunk → embedding → vector DB → search
  成本: 50万行 ≈ 10-30min 预处理

Sirchmunk (新):
  codebase → 直接搜索 (蒙特卡洛采样)
  成本: <500ms 首次搜索, 0 预处理
```

### 3. 智慧城市场景收益

| 场景 | 传统RAG | Sirchmunk |
|------|:--:|:--:|
| 50万行代码首次索引 | 10-30min | **0ms** |
| 代码变更后重新索引 | 增量索引 | **即时可用** |
| 跨语言搜索 (Rust+Python+Go) | 多模型embedding | **原生支持** |
| 搜索结果更新 | 手动触发 | **自动进化** |

---

## MCP 配置 (待激活)

```
# pip install sirchmunk
# 然后重启 CarpAI Server 即可
```

## 与现有 carpai-rag 的关系

| 组件 | 用途 | 保留？ |
|------|------|:--:|
| `carpai-rag` | 语义搜索 + 知识库 | ✅ 语义场景 |
| Sirchmunk | 原始代码搜索 | ✅ 实时场景 |
| 两者互补 | rag=语义, sirchmunk=实时 | ✅ |

---

## 推荐

🟢 强烈推荐集成。对智慧城市 25-50万行项目的价值:
- 消除 RAG 预处理延迟 (10-30min → 0)
- 代码变更即时可搜索
- MCP 原生支持，5 分钟即可接入
