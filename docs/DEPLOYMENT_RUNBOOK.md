# CarpAI 最小部署 Runbook

## 前置要求
- Rust 1.80+, Git 2.40+, Docker 24+ (Sandbox), GPU Driver 535+ (Remote)

## 构建
```bash
cargo build --release --no-default-features --features server-team
./target/release/carpai --version
```

## 配置: cp config/server.production.toml carpai.toml
## 启动: nohup ./target/release/carpai serve --config carpai.toml &
## 健康: curl http://localhost:8080/health
## 日志: tail -f ~/.carpai/logs/carpai-YYYY-MM-DD.log
## 重置: rm -rf ~/.carpai/builds/current/
