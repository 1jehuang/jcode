# CarpAI 自主实验协议：修复编译错误

> AutoResearch 风格协议 | 人类定义目标，Agent 自主执行  
> 包含 Iron Laws（Superpowers SDD 验证门）+ 微任务规划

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

## 铁律 (Iron Laws)
enforce_gate: true
enforce_tdd: false
gate_commands:
  - cargo check --message-format short
  - cargo test --no-fail-fast
banned_excuses:
  - "应该能工作"
  - "之前通过过"
  - "我很累了"

## 微任务 (Micro Tasks)
- id: MT01
  description: "定位所有编译错误来源"
  target_file: src/lib.rs
  verification:
    - description: "确认 cargo check 输出中错误数量"
      command: "cargo check --message-format short 2>&1 | grep error | wc -l"
      success_criteria: "输出数字"
      blocking: false
- id: MT02
  description: "修复第一个编译错误"
  target_file: src/lib.rs
  depends_on: ["MT01"]
  verification:
    - description: "确认该错误消失"
      command: "cargo check --message-format short"
      success_criteria: "error count decreased by at least 1"
      blocking: true
- id: MT03
  description: "运行全部测试确保无回归"
  target_file: null
  depends_on: ["MT02"]
  verification:
    - description: "所有测试通过"
      command: "cargo test --no-fail-fast"
      success_criteria: "0 failures"
      blocking: true
