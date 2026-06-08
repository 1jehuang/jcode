# CarpAI Reasonix Multi-Layer KV Cache — 部署指南

> 三层架构: Client(95%+) → Server(98%+) → Storage(4-tier)
> 验证: 12 files across 4 crates, fully wired

---

## 架构验证

```
dscarp-lapce ──┐
deepseek-carp ─┼──▶ MultiClientCache (Client-side, >95%)
carpai-desk ───┘       │
                        │ prefix_hash
                        ▼
               ┌─────────────────────┐
               │  CacheWarmingEngine  │  ← Server-side (本次新增)
               │  (Server, >98%)      │
               │                     │
               │  ① register_prefix  │  ← 每次 gRPC 请求
               │  ② persist_to_disk  │  ← 每 5min 持久化
               │  ③ load_on_restart  │  ← 启动秒级恢复
               │  ④ cleanup_stale    │  ← 7d TTL + hourly
               └─────────┬───────────┘
                         │
               ┌─────────▼───────────┐
               │  KVCacheStorage      │  ← 4层存储 (已有)
               │  GPU→RAM→NVMe→XSKY   │
               └─────────────────────┘
```

## 验证清单

| # | 组件 | 文件 | 状态 |
|---|------|------|:--:|
| 1 | Client: 全局单例 | `src/multi_client_cache.rs` | ✅ |
| 2 | Client: Turn 检查 | `src/agent/turn_loops.rs` | ✅ |
| 3 | Client: 启动初始化 | `src/agent/startup_wiring.rs` | ✅ |
| 4 | Client: 性能报告 | `src/performance_wiring.rs` | ✅ |
| 5 | Client: 模块注册 | `src/lib.rs` | ✅ |
| 6 | Server: 前缀生命周期 | `crates/carpai-server/src/enterprise/cache_warming.rs` | ✅ |
| 7 | Server: gRPC 注册 | `crates/carpai-server/src/grpc/agent_service.rs` | ✅ |
| 8 | Server: 启动初始化 | `crates/carpai-server/src/enterprise/enterprise.rs` | ✅ |
| 9 | Server: 模块导出 | `crates/carpai-server/src/enterprise/mod.rs` | ✅ |
| 10 | Infra: 4层存储 | `crates/carpai-server/src/enterprise/kv_cache_storage.rs` | ✅ |
| 11 | Infra: 前缀快照 | `crates/carpai-core/src/completion/cache_aware.rs` | ✅ |
| 12 | Infra: 指纹管理 | `src/perf_transplants.rs` | ✅ |

## 预期效果

```
不间断运行:   Client 95% × Server 98% → ~98%+ (接近 Reasonix 99.8%)
Server 重启:  0% → 秒级恢复 95%+ (load_from_persistent)
全新部署:    请求 1: 0%, 请求 N: 95%+ (前缀自动注册)
```

## 环境变量

```bash
# 可选: 覆盖默认存储后端 (默认 NVMe)
KV_CACHE_STORAGE_TYPE=nvme    # memory | nvme | xsky_ai_mesh
```
