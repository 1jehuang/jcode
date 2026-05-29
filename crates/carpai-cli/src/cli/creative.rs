//! Qwencode-inspired Creative Code Commands
//!
//! This module provides CLI commands for creative code generation,
//! 3D graphics generation, physics simulation, dual-model validation, and summarization.

use anyhow::Result;
use carpai_core::creative::{
    CreativeCodeGenerator,
    GraphicsGenerator,
    PhysicsSimulator,
    preview_generated_html,
};

/// Run creative code generation command
pub async fn run_creative_command(
    prompt: &str,
    output_file: Option<&str>,
    preview: bool,
) -> Result<()> {
    let generator = CreativeCodeGenerator::new();
    let code = generator.generate_creative_code(prompt).await;

    if preview && (output_file.is_none() || output_file.as_ref().map(|f| f.ends_with(".html")).unwrap_or(false)) {
        let temp_path = preview_generated_html(&code)?;
        println!("✓ Preview opened at: {}", temp_path);
    } else if let Some(file) = output_file {
        std::fs::write(file, code)?;
        println!("✓ Creative code written to: {}", file);
    } else {
        println!("\n=== Generated Creative Code ===\n");
        println!("{}", code);
        println!("\n===============================\n");
    }

    Ok(())
}

/// Validate generated code using helper model
pub async fn run_validate_command(
    file: &str,
) -> Result<()> {
    let generator = CreativeCodeGenerator::new();
    let code = std::fs::read_to_string(file)?;

    if generator.has_helper() {
        let validated = generator.validate_code(&code).await?;
        if validated != code {
            std::fs::write(file, &validated)?;
            println!("✓ Code validated and fixed, written to: {}", file);
        } else {
            println!("✓ Code validated - no issues found");
        }
    } else {
        println!("⚠ Helper model (TinyLlama) not configured, skipping validation");
    }

    Ok(())
}

/// Summarize code using helper model
pub async fn run_summarize_command(
    file: &str,
) -> Result<()> {
    let generator = CreativeCodeGenerator::new();
    let code = std::fs::read_to_string(file)?;

    if generator.has_helper() {
        let summary = generator.summarize_code(&code).await?;
        println!("\n=== Code Summary ===\n");
        println!("{}", summary);
        println!("\n===================\n");
    } else {
        println!("⚠ Helper model (TinyLlama) not configured, cannot summarize");
    }

    Ok(())
}

/// Run 3D graphics generation command
pub async fn run_graphics_command(
    prompt: &str,
    preset: Option<&str>,
    output_file: Option<&str>,
    preview: bool,
) -> Result<()> {
    let generator = GraphicsGenerator::new();

    let code = match preset {
        Some("earth") => generator.generate_3d_earth().await,
        Some("solar") => generator.generate_solar_system().await,
        Some("cube") => generator.generate_3d_scene("创建一个旋转的彩色立方体").await,
        Some("particles") => generator.generate_3d_scene("创建一个粒子效果，星星在宇宙中飘动").await,
        _ => generator.generate_3d_scene(prompt).await,
    };

    if preview && (output_file.is_none() || output_file.as_ref().map(|f| f.ends_with(".html")).unwrap_or(false)) {
        let temp_path = preview_generated_html(&code)?;
        println!("✓ Preview opened at: {}", temp_path);
    } else if let Some(file) = output_file {
        std::fs::write(file, code)?;
        println!("✓ 3D graphics code written to: {}", file);
    } else {
        println!("\n=== Generated 3D Graphics Code ===\n");
        println!("{}", code);
        println!("\n===================================\n");
    }

    Ok(())
}

/// Run physics simulation command
pub async fn run_physics_command(
    prompt: &str,
    preset: Option<&str>,
    output_file: Option<&str>,
    preview: bool,
) -> Result<()> {
    let simulator = PhysicsSimulator::new();

    let code = match preset {
        Some("ball") => simulator.simulate_ball_rotation().await,
        Some("chimney") => simulator.simulate_chimney_demolition().await,
        Some("domino") => simulator.simulate_physics("创建多米诺骨牌倒塌的物理模拟").await,
        Some("fluid") => simulator.simulate_physics("创建一个简单的流体物理模拟，用粒子表示").await,
        _ => simulator.simulate_physics(prompt).await,
    };

    if preview && (output_file.is_none() || output_file.as_ref().map(|f| f.ends_with(".html")).unwrap_or(false)) {
        let temp_path = preview_generated_html(&code)?;
        println!("✓ Preview opened at: {}", temp_path);
    } else if let Some(file) = output_file {
        std::fs::write(file, code)?;
        println!("✓ Physics simulation code written to: {}", file);
    } else {
        println!("\n=== Generated Physics Simulation ===\n");
        println!("{}", code);
        println!("\n=====================================\n");
    }

    Ok(())
}

/// Show available presets
pub fn list_presets() {
    println!("\n=== Available Presets ===\n");
    println!("Graphics Presets:");
    println!("  --preset=earth    - 3D Earth visualization");
    println!("  --preset=solar    - Solar system simulation");
    println!("  --preset=cube     - Rotating colored cube");
    println!("  --preset=particles- Star particle effects in space");
    println!("\nPhysics Presets:");
    println!("  --preset=ball     - Ball rotation along cube edges");
    println!("  --preset=chimney  - Chimney demolition simulation");
    println!("  --preset=domino   - Domino chain reaction simulation");
    println!("  --preset=fluid    - Simple fluid particle simulation");
    println!("\nUsage tips:");
    println!("  Add --preview to automatically open in browser");
    println!("  Use --output=file.html to save to a file");
    println!();
}
