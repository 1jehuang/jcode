//! Adapters — 原生 Ruflo + Parallax 集成层
//!
//! CarpAI 不自己实现推理和规划，通过适配器调用原生版本。
//! 原生 Ruflo/Parallax 升级 → 适配器配置更新 → CarpAI 零代码改动。

pub mod parallax_adapter;
pub mod ruflo_adapter;

pub use parallax_adapter::ParallaxAdapter;
pub use ruflo_adapter::{RufloAdapter, RufloTaskPlan, RufloStep};
