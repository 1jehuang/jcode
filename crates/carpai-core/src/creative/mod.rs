//! Creative features module (Qwencode-inspired)
//!
//! This module provides creative code generation capabilities inspired by Qwencode,
//! including 3D graphics generation, physics simulation, and creative code creation.

pub mod graphics;
pub mod physics;
pub mod creative_code;
pub mod preview;
pub mod model_manager;

pub use graphics::GraphicsGenerator;
pub use physics::PhysicsSimulator;
pub use creative_code::CreativeCodeGenerator;
pub use preview::{preview_html, preview_generated_html};
pub use model_manager::{
    ModelManager,
    DeploymentMode,
    ModelType,
    TaskComplexity,
    ModelConfig,
    ModelStatusReport,
};