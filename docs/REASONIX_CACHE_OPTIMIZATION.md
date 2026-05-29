# Reasonix 缓存优化集成方案
> 将 DeepSeek Reasonix 的 append-only prefix-cache 设计引入 CarpAI

## 核心理念

Reasonix 实现 99.82% 缓存命中率的核心是 **"字节稳定的 prefix-cache + append-only 循环"**：
- 上下文分为 **前缀区**（固定不变）、**历史区**（只追加不重写）、**草稿区**（临时处理）
- 每次请求的前半部分字节与上一次完全相同 → DeepSeek 自动命中 KV 缓存

## CarpAI 可借鉴的 4 个层面

### 1. 会话存储层（已有，需增强）

| 当前状态 | 目标状态 |
|----------|----------|
| `LocalFileSessionStore` JSONL append-only | ✅ 已实现（Phase 1A） |
| 未区分前缀/历史/草稿区 | ⏳ 需要在 `ContextBuilder` 中实现 3 区域划分 |
| 无缓存命中追踪 | ⏳ 添加 `CacheTracker` 统计 |

**实现要点**：
- 系统提示 + 固定指令 → 前缀区（会话有效期内不变）
- 已完成的对话轮次 → 历史区（JSONL append-only，不修改）
- 当前生成过程 → 草稿区（临时，完成后归入历史区）

### 2. CompletionEngine 层（核心改动）

```rust
/// 缓存感知的上下文组装器
pub struct CacheAwareContextBuilder {
    /// 固定前缀（系统提示 + 工具定义）
    prefix: Vec<ChatMessage>,
    /// 历史消息区（追加不修改）
    history: Vec<ChatMessage>,
    /// 草稿区（当前回合临时内容）
    draft: Vec<ChatMessage>,
}
```

**实现策略**：
- `prefix` 在会话创建时确定，仅含系统指令和工具 schemas
- `history.append(msg)` 在每轮完成后调用
- `draft` 在每轮开始时清空，存放当前生成的 tool_calls/中间结果
- 发送给 API 时：`prefix + history + draft`，保持前缀字节完全一致

### 3. 工具调用修复层

Reasonix 的 4 轮工具调用校验机制：
1. **JSON 格式校验** — 确保 tool_call 的 parameters 是合法 JSON
2. **参数完整性校验** — 检查必填字段是否存在
3. **重复调用检测** — 同一工具名 + 参数是否已执行过
4. **截断修复** — 处理 JSON 被 token 限制截断的情况

可以在 `LocalToolExecutor::validate()` 中实现类似逻辑。

### 4. 成本控制层

| Reasonix 策略 | CarpAI 对应组件 |
|--------------|----------------|
| 默认用便宜模型 | `AutoFallbackRouter` 已有 |
| 困难任务自动升级 | `ModelSelectionConstraints` 已有 |
| 失败触发切换 | `FallbackChain` 已有 |
| 每轮压缩上下文 | `CompactionSnapshot` + `session_gc` 已有 |

## 集成路线图

| 阶段 | 任务 | 估算 |
|------|------|------|
| **P0** | CacheAwareContextBuilder 实现 | 4h |
| **P0** | 3 区域上下文分区 | 2h |
| **P1** | 工具调用修复 4 轮校验 | 3h |
| **P1** | 缓存命中率追踪 + 统计 | 2h |
| **P2** | 智能上下文压缩（基于缓存效率） | 3h |
| **P2** | 自动模型切换优化（参考成本分析） | 2h |

## 预期效果

- **DeepSeek API**: 缓存命中率从 ~60% → 90%+（输入 token 成本降至 1/5）
- **自有模型**: 减少 KV 缓存重复计算，响应延迟降低 30-50%
- **多轮对话**: 长会话（50+ 轮）成本不线性增长
