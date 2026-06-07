# CarpAI 自主实验协议：修复编译错误

> AutoResearch 风格协议 | 人类定义目标，Agent 自主执行

## 目标
- 消除所有 cargo check 编译错误
- 让项目达到零错误可编译状态
- 修复过程中不引入新的 clippy 警告

## 可编辑文件
- src/lib.rs
- src/main.rs
- src/**/*.rs
- crates/carpai-*/src/**/*.rs

## 不可触碰
- Cargo.toml
- Cargo.lock
- crates/*/Cargo.toml
- .github/**/*

## 评分规则
type: cargo-check
metric: error_count
direction: lower

## 停止条件
max_iterations: 30
target_score: 0
early_stop_rounds: 5
max_minutes: 60

## 时间预算
per_iteration_seconds: 120
