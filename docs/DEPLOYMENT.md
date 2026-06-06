# CarpAI 生产部署指南

> 日期: 2026-06-06

---

## 一、架构概览

```
┌──────────────────────────────────────────────────────────┐
│                   CarpAI Deployment                      │
│  ┌─────────────┐  ┌─────────────┐  ┌─────────────────┐  │
│  │  carpai-cli   │  │ carpai-server│  │  IDE Plugins    │  │
│  │  (TUI client) │  │ (gRPC+REST) │  │  (VSCode/JB/NV) │  │
│  └──────┬───────┘  └──────┬──────┘  └────────┬────────┘  │
│         │                 │                   │           │
│         └─────────────────┼───────────────────┘           │
│                           │                               │
│                    ┌──────▼──────┐                        │
│                    │  carpai-core │  (Business Logic)     │
│                    └──────────────┘                        │
│                           │                               │
│         ┌─────────────────┼───────────────────┐           │
│         ▼                 ▼                   ▼           │
│  ┌──────────────┐ ┌──────────────┐ ┌──────────────────┐  │
│  │ SQLite/Postgres│ │ Redis Cache  │ │ Federated GPU    │  │
│  │ (session+user) │ │ (L3 cache)   │ │ (distributed inf) │  │
│  └──────────────┘ └──────────────┘ └──────────────────┘  │
└──────────────────────────────────────────────────────────┘
```

## 二、产品形态

| 产品 | Feature Flag | 目标用户 | 规格 |
|------|-------------|---------|------|
| CLI Client | `default = ["cli", "pdf"]` | 个人开发者 | 本地 TUI |
| Server Team | `--features server-team` | 2-24 人团队 | gRPC + Redis + GPU 共享 |
| Server Enterprise | `--features server-enterprise` | 50-5000 人企业 | 全功能 + 等保合规 |

## 三、构建

### 3.1 命令行客户端 (默认)

```bash
cargo build --release
# 输出: target/release/carpai
```

### 3.2 小团队版 Server

```bash
cargo build --release --no-default-features --features server,server-team,jemalloc
# 输出: target/release/carpai-server
```

### 3.3 企业版 Server

```bash
cargo build --release --no-default-features --features server,server-enterprise,jemalloc,embeddings
# 输出: target/release/carpai-server
```

### 3.4 构建优化

```bash
# 生产优化 (thin LTO)
cargo build --profile release-lto --no-default-features --features server,server-enterprise,jemalloc

# 内存分配器 (推荐生产环境)
cargo build --release --features jemalloc
```

## 四、部署

### 4.1 Docker (推荐)

```dockerfile
FROM rust:1.85-slim-bookworm AS builder
RUN apt-get update && apt-get install -y protobuf-compiler pkg-config libssl-dev
WORKDIR /app
COPY . .
RUN cargo build --profile release-lto --no-default-features \
    --features server,server-enterprise,jemalloc

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/carpai-server /usr/local/bin/
EXPOSE 8080 9090 9091
CMD ["carpai-server", "--bind", "0.0.0.0:8080"]
```

### 4.2 裸机部署

```bash
# 1. 编译
cargo build --profile release-lto --features jemalloc

# 2. 安装
sudo cp target/release/carpai-server /usr/local/bin/

# 3. 配置
mkdir -p /etc/carpai
cat > /etc/carpai/config.toml << 'EOF'
[server]
bind = "0.0.0.0:8080"
grpc_port = 9090

[cache]
l1_capacity = 100000
l2_capacity_mb = 1024
static_prefix_ttl_secs = 1800

[database]
url = "postgres://carpai:password@localhost/carpai"
max_connections = 20
EOF

# 4. 启动
CARPAI_CONFIG=/etc/carpai/config.toml carpai-server
```

### 4.3 Systemd Service

```ini
[Unit]
Description=CarpAI Enterprise Server
After=network.target postgresql.service redis.service

[Service]
Type=simple
User=carpai
ExecStart=/usr/local/bin/carpai-server --config /etc/carpai/config.toml
Restart=on-failure
RestartSec=5
Environment="RUST_LOG=info,carpai=debug"
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
```

## 五、配置

### 5.1 环境变量

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `CARPAI_CONFIG` | `~/.carpai/config.toml` | 配置文件路径 |
| `CARPAI_LOG_DIR` | `~/.carpai/logs/` | 日志目录 |
| `RUST_LOG` | `info` | 日志级别 |
| `CARPAI_DASHBOARD_PORT` | `3000` | 监控面板端口 |
| `CARPAI_MULTI_RUNTIME` | `false` | 多运行时模式 |

### 5.2 关键配置项

```toml
# 缓存优化 (P1-P4)
[cache]
target_hit_rate = 0.85          # 目标命中率
static_prefix_ttl_secs = 1800   # 30分钟静态前缀
dynamic_suffix_ttl_secs = 300   # 5分钟动态后缀
hot_path_threshold = 5           # 5次访问标记热点
prefetch_window_size = 3         # 预测窗口

# 并发控制
[concurrency]
max_concurrent = 500
p99_target_ms = 2000

# GPU 调度
[gpu]
discovery_enabled = true
routing_strategy = "session_affinity"
```

## 六、监控

### 6.1 Prometheus Metrics

```
carpai_cache_hit_rate          # 缓存命中率 (目标: 85-92%)
carpai_active_sessions         # 活跃 session 数
carpai_gpu_utilization         # GPU 利用率
carpai_request_latency_p99     # P99 延迟 (目标: <2s)
carpai_tokens_saved_total     # 累计节省 token 数
```

### 6.2 健康检查

```bash
# Health check
curl http://localhost:8080/health

# gRPC health
grpcurl -plaintext localhost:9090 grpc.health.v1.Health/Check
```

## 七、常见问题

### Q: 缓存命中率低于预期怎么办？
```bash
# 检查缓存统计
carpai perf cache-stats
# 应显示: L1/L2/L3/Semantic 分层命中数

# 预热静态前缀
carpai perf warmup-prefixes
```

### Q: 编译错误排查
```bash
# 分步检查
cargo check -p carpai-core
cargo check -p carpai-unified-scheduler
cargo check -p carpai-protocol
cargo check --lib -p carpai  # 根 crate
```

### Q: 日志查看
```bash
tail -f ~/.carpai/logs/carpai-$(date +%Y-%m-%d).log
```

---

**当前状态**: Alpha — 核心功能可用，生产部署前需完成:
- [ ] 完整编译通过 (最后一个 E0502 和 jcode_micro_ci 已修复)
- [ ] 500 并发压力测试
- [ ] 缓存命中率调优至 85%+
- [ ] 安全合规模块 (WAF/DDoS)
