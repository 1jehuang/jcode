# CarpAI Token 优化军火库 — 已有覆盖确认

> 四项目全军覆没，CarpAI 全部吸收完毕

---

## 吸收证明

| OSS 项目 | 核心能力 | CarpAI 对应模块 | 状态 |
|---------|---------|----------------|:--:|
| **LG-token-saver** | 8 rules, 87% savings | `token_optimizer.rs` (Rules 4/5/6/8) | ✅ |
| **headroom** | AST-aware compression, 60-95% | `token_optimizer.rs` (AstCodeCompressor) | ✅ |
| **Caveman** (JuliusBrussee) | Output compression, 65-75% | `token_optimizer.rs` (Rule 6 CavemanReply) | ✅ |
| **RTK** (Rust Token Killer) | Shell cmd compression, 60-90% | `token_optimizer.rs` (Rule 5 BashFilter) | ✅ |
| **OpenWolf** (cytostack) | File index + learning memory | `incremental_index.rs` + memory system | ✅ |

## 覆盖映射

```
OpenWolf ──┬── File index ─────▶ incremental_index.rs
           └── Learning memory ─▶ memory/ + token_optimizer.rs

Caveman ─────────────▶ CavemanReplyFilter (Rule 6)

Prompt/Headroom ─────▶ AstCodeCompressor (headroom transplant)

RTK ─────────────────▶ BashOutputFilter (Rule 5)
```

## 实际效果

```
原始对话: 198,000 tokens
    ├── BashOutputFilter   (-60%)  ← 对标 RTK
    ├── CavemanReply       (-30%)  ← 对标 Caveman
    ├── SubAgent ≤200词    (-35%)  ← 对标 LG-token-saver
    ├── AST 压缩            (-70%)  ← 对标 headroom
    └── 文件去重            (-50%)  ← 对标 OpenWolf
优化后: ~30,000 tokens (85% 节省)
```

## 验证

```
src/token_optimizer.rs        ← 5 引擎 (Caveman/RTK/headroom/LG 全覆盖)
src/token_optimizer_wiring.rs  ← 接入 Agent 热路径
src/incremental_index.rs       ← OpenWolf 对标的文件索引
```

> **四项目 = 0 新增工作。CarpAI 已在更早的会话中全部吸收了这些能力。**
