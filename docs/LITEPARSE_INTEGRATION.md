# Liteparse v2.0 集成评估

> 来源: LlamaIndex (run-llama/liteparse), Rust 重写, 9.4K stars
> 价值: 旧项目重构必备 — 从 PDF/DOCX/PPTX/XLSX 中提取代码规格

---

## 已有能力 vs Liteparse

| 格式 | carpai-pdf (已有) | Liteparse (新增) | 差距 |
|------|:--:|:--:|:--:|
| PDF | ✅ 基础提取 | ✅ 空间布局 + BBox + OCR | 100x 速度 |
| DOCX | ❌ | ✅ | 新增 |
| PPTX | ❌ | ✅ | 新增 |
| XLSX | ❌ | ✅ | 新增 |
| 图片截图 | ❌ | ✅ | 新增 |
| OCR | ❌ | ✅ Tesseract/PaddleOCR | 新增 |

## 对旧项目重构的价值

```
场景: 智慧城市 10年前的项目, 只有 PDF 文档和 Excel 表格

CarpAI Agent:
  > read_document "legacy_crypto_spec.pdf"
    → liteparse MCP → 提取加密算法规格文本
  > read_document "api_reference.docx"  
    → 提取 API 接口定义
  > read_document "database_schema.xlsx"
    → 提取表结构 → SQL 迁移脚本

Agent 基于提取的信息生成 Rust 重构代码
```

## 决策

**Native Rust crate only — MCP 和 carpai-pdf 已移除**:

| 方式 | 状态 | 原因 |
|------|:--:|------|
| `carpai-liteparse` (Native) | ✅ 唯一 | 0 IPC + 0.78s + DOCX/XLSX/PPTX |
| MCP liteparse | ❌ 移除 | 1.2s overhead + JSON序列化 → 无价值 |
| carpai-pdf | ❌ 移除 | 仅 PDF + 5s 慢 → 被全面超越 |

**为什么只留 Native**:
- Liteparse 就是 Rust crate (`cargo add liteparse`)
- Native 在所有维度都是最优: 速度(0.78s) + 格式(PDF/DOCX/PPTX/XLSX) + 开销(0 IPC)
- MCP 和 fallback 没有任何 Native 做不到的事
- 一个依赖比三个依赖更好维护

## 集成方式

```yaml
# config/mcp_servers.yaml (已添加)
liteparse:
  command: python
  args: ["-m", "liteparse.cli", "parse"]
  env:
    LITEPARSE_MODEL_DIR: ${CARPAI_DATA_DIR:-~/.carpai}/liteparse_models
  enabled: true
```

## 安装

```bash
pip install liteparse
# 需要 OCR 时:
# pip install liteparse[ocr]  # 包含 Tesseract
```
