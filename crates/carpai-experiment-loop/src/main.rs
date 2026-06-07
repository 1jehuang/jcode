//! # carpai-experiment — CLI 入口
//!
//! ```bash
//! # 运行实验循环
//! carpai-experiment run --program carpai-program.md
//!
//! # Dry-run 模式（不修改文件）
//! carpai-experiment run --program carpai-program.md --dry-run
//!
//! # JSON 输出
//! carpai-experiment run --program carpai-program.md --json
//!
//! # SKILL.md 生成器
//! carpai-experiment gen-skills --workspace .
//!
//! # CLI 包装器（对任意项目生成 CLI）
//! carpai-experiment wrap --target ./my-project --output ./cli-out
//! ```

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "carpai-experiment",
    version,
    about = "CarpAI Experiment Loop — AutoResearch-style autonomous code optimization"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 运行自主实验循环
    Run {
        /// 实验协议文件路径 (carpai-program.md)
        #[arg(short, long, default_value = "carpai-program.md")]
        program: PathBuf,

        /// 工作区根目录
        #[arg(short = 'C', long, default_value = ".")]
        workspace: PathBuf,

        /// Dry-run 模式（不实际修改文件）
        #[arg(long)]
        dry_run: bool,

        /// 输出 JSON 报告
        #[arg(long)]
        json: bool,

        /// 报告输出路径（默认 stdout）
        #[arg(short, long)]
        output: Option<PathBuf>,
    },

    /// 从 workspace 生成 SKILL.md 文件
    GenSkills {
        /// 工作区根目录
        #[arg(short = 'C', long, default_value = ".")]
        workspace: PathBuf,

        /// 输出目录（默认 .carpai/skills）
        #[arg(short, long)]
        output: Option<PathBuf>,
    },

    /// 为任意项目生成 CLI 包装器
    Wrap {
        /// 目标项目路径
        #[arg(short, long, default_value = ".")]
        target: PathBuf,

        /// 输出目录
        #[arg(short, long, default_value = "./generated-cli")]
        output: PathBuf,

        /// CLI 名称
        #[arg(short, long)]
        name: Option<String>,

        /// Dry-run 模式
        #[arg(long)]
        dry_run: bool,
    },

    /// 并行实验模式 — Git Worktree Hub-and-Spoke
    Parallel {
        /// 实验协议文件路径
        #[arg(short, long, default_value = "carpai-program.md")]
        program: PathBuf,

        /// 工作区根目录
        #[arg(short = 'C', long, default_value = ".")]
        workspace: PathBuf,

        /// 假设列表（逗号分隔）
        #[arg(short, long)]
        hypotheses: String,

        /// 最大 Worker 数（0=自动）
        #[arg(short = 'w', long, default_value = "0")]
        workers: usize,

        /// Dry-run 模式
        #[arg(long)]
        dry_run: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Run {
            program,
            workspace,
            dry_run,
            json,
            output,
        } => {
            use carpai_experiment_loop::{ExperimentLoop, LoopConfig};

            let config = LoopConfig {
                program_path: program,
                workspace_root: workspace,
                dry_run,
                report_format: if json { "json".to_string() } else { "text".to_string() },
                report_path: output,
            };

            let mut loop_engine = ExperimentLoop::new(config)?;
            let report = loop_engine.run().await?;

            if json {
                println!("{}", report.to_json());
            } else {
                println!("{}", report.to_text());
            }
        }

        Commands::GenSkills { workspace, output } => {
            use carpai_experiment_loop::skill_gen::{SkillGenConfig, SkillGenerator};

            let config = SkillGenConfig {
                output_dir: output.unwrap_or_else(|| PathBuf::from(".carpai/skills")),
                ..Default::default()
            };

            let generator = SkillGenerator::new(config);
            let skills = generator.generate_from_workspace(
                workspace.to_str().unwrap_or("."),
            )?;

            generator.write_all(&skills)?;

            println!("Generated {} SKILL.md files", skills.len());
            for skill in &skills {
                println!("  - {}: {}", skill.frontmatter.name, skill.frontmatter.description);
            }
        }

        Commands::Wrap {
            target,
            output,
            name,
            dry_run,
        } => {
            use carpai_cli_wrapper::{CliWrapperPipeline, PipelineConfig};

            let config = PipelineConfig {
                target_path: target,
                output_dir: output,
                cli_name: name,
                dry_run,
                ..Default::default()
            };

            let mut pipeline = CliWrapperPipeline::new(config);
            let result = pipeline.run().await?;

            if result.success {
                println!("✅ CLI wrapper generated at: {}", result.output_dir.display());
                if let Some(entry) = &result.cli_entry {
                    println!("   Entry point: {}", entry.display());
                }
                if let Some(skill) = &result.skill_md_path {
                    println!("   SKILL.md: {}", skill.display());
                }
            } else {
                eprintln!("❌ Pipeline failed:");
                for err in &result.errors {
                    eprintln!("   - {}", err);
                }
            }
        }

        Commands::Parallel {
            program,
            workspace,
            hypotheses,
            workers,
            dry_run,
        } => {
            use carpai_experiment_loop::{
                ExperimentLoop, LoopConfig,
                orchestrator::WorkerTask,
            };

            let config = LoopConfig {
                program_path: program,
                workspace_root: workspace,
                dry_run,
                ..Default::default()
            };

            let loop_engine = ExperimentLoop::new(config)?;

            // 解析假设列表
            let tasks: Vec<WorkerTask> = hypotheses
                .split(',')
                .enumerate()
                .map(|(i, h)| WorkerTask {
                    id: format!("worker-{}", ('a' as u8 + i as u8) as char),
                    hypothesis: h.trim().to_string(),
                    edit_plan: None,
                })
                .collect();

            println!("Parallel experiment: {} workers, {} tasks",
                if workers == 0 { "auto".to_string() } else { workers.to_string() },
                tasks.len());
            println!("  Hypotheses:");
            for task in &tasks {
                println!("    {}: {}", task.id, task.hypothesis);
            }

            let results = loop_engine.run_parallel(tasks).await?;

            println!("\nResults:");
            for r in &results {
                let icon = match r.status {
                    carpai_experiment_loop::worktree::WorkerStatus::Success => "✅",
                    carpai_experiment_loop::worktree::WorkerStatus::Failed => "❌",
                    carpai_experiment_loop::worktree::WorkerStatus::Crashed => "💥",
                    carpai_experiment_loop::worktree::WorkerStatus::Discarded => "🗑️",
                };
                println!("  {} {}: score={:.2} diff={} {}",
                    icon, r.worker_id, r.score, r.diff_size, r.hypothesis);
            }
        }
    }

    Ok(())
}
