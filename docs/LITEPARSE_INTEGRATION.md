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

**MCP 集成 (非深度 Rust crate)**: 
- Liteparse 是 Python 包 (`pip install liteparse`)
- 自带 CLI, 通过 MCP 调用即可
- 不需要深度 Rust 集成 (carpai-pdf 作为轻量 fallback 已足够)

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
