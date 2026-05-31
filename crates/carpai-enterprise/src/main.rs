//! CarpAI Enterprise — 企业版一体化安装程序
//!
//! 首次运行自动：
//!   1. 检查 Node.js / Python 环境
//!   2. 解压内嵌的 Ruflo + Parallax 源码
//!   3. 安装依赖（npm install / pip install）
//!   4. 启动 CarpAI Server + Parallax Master + Ruflo MCP
//!
//! 后续运行直接启动服务，无需重复安装。

use std::path::PathBuf;

mod installer;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().collect();

    // 首次运行：安装
    if args.len() == 1 || args.get(1).map(|s| s.as_str()) == Some("install") {
        installer::run().await?;
        return Ok(());
    }

    // 日常运行：启动 Server
    if args.get(1).map(|s| s.as_str()) == Some("serve") {
        println!("CarpAI Enterprise Server starting...");
        println!("  Max clients: 200");
        println!("  Max workers: 100");
        println!("  Enterprise mode: enabled");

        // 确保依赖就绪
        installer::ensure_deps().await?;

        // 委托给 carpai-server
        carpai_server::run_with_config(config_path()?).await?;
        return Ok(());
    }

    // 其他命令透传给 carpai-server
    carpai_server::run_with_args(args).await?;
    Ok(())
}

fn config_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let dir = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("CarpAI");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("enterprise.toml"))
}
