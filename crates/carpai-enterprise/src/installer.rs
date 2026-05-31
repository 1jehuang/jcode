//! CarpAI Enterprise — 自动安装器
//!
//! 首次运行时自动安装 Node.js + Ruflo + Python + Parallax。
//! 后续运行跳过安装，直接启动服务。

use std::path::PathBuf;
use std::process::Command;

/// 一键安装（首次运行）
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    println!("╔══════════════════════════════════╗");
    println!("║  CarpAI Enterprise Installer     ║");
    println!("║  v{}                        ║", env!("CARGO_PKG_VERSION"));
    println!("╚══════════════════════════════════╝");
    println!();

    let dir = data_dir();

    // 1. Node.js
    println!("[1/4] Checking Node.js...");
    let node_ok = check_node().await;
    if !node_ok {
        println!("  Installing Node.js portable...");
        install_node(&dir).await?;
    }

    // 2. Ruflo
    println!("[2/4] Installing Ruflo...");
    install_ruflo(&dir).await?;

    // 3. Python
    println!("[3/4] Checking Python...");
    let py_ok = check_python().await;
    if !py_ok {
        println!("  Installing Python embedded...");
        install_python(&dir).await?;
    }

    // 4. Parallax
    println!("[4/4] Installing Parallax...");
    install_parallax(&dir).await?;

    println!();
    println!("╔══════════════════════════════════╗");
    println!("║  Installation complete!          ║");
    println!("║                                  ║");
    println!("║  Run: carpai-enterprise serve    ║");
    println!("║  Config: {}\\enterprise.toml  ║", dir.display());
    println!("╚══════════════════════════════════╝");

    Ok(())
}

/// 确保依赖就绪（日常运行时的快速检查）
pub async fn ensure_deps() -> Result<(), Box<dyn std::error::Error>> {
    let dir = data_dir();
    let ruflo_ok = dir.join("ruflo-core").join("package.json").exists();
    let parallax_ok = dir.join("parallax-cluster").join("pyproject.toml").exists();

    if !ruflo_ok || !parallax_ok {
        run().await?;
    }
    Ok(())
}

// ── 各组件安装 ────────────────────────────────────────────────────

fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("CarpAI")
}

async fn check_node() -> bool {
    Command::new("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

async fn check_python() -> bool {
    Command::new("python").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

async fn install_node(dir: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    // 下载 Node.js 便携版到 data_dir/node/
    let node_dir = dir.join("node");
    std::fs::create_dir_all(&node_dir)?;

    let url = "https://nodejs.org/dist/v22.12.0/node-v22.12.0-win-x64.zip";
    let zip_path = dir.join("node.zip");

    println!("  Downloading Node.js...");
    let resp = reqwest::blocking::get(url)?;
    std::fs::write(&zip_path, resp.bytes()?)?;

    println!("  Extracting...");
    // 解压 zip
    let file = std::fs::File::open(&zip_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    archive.extract(&node_dir)?;
    std::fs::remove_file(&zip_path)?;

    println!("  Node.js installed to {}", node_dir.display());
    Ok(())
}

async fn install_ruflo(dir: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let ruflo_dir = dir.join("ruflo-core");

    // 从内嵌的 vendor/ruflo-core.zip 解压
    let vendor_zip = include_bytes!("../../vendor/ruflo-core.zip");
    let zip_path = dir.join("ruflo-core.zip");
    std::fs::write(&zip_path, vendor_zip)?;

    let file = std::fs::File::open(&zip_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    std::fs::create_dir_all(&ruflo_dir)?;
    archive.extract(&ruflo_dir)?;
    std::fs::remove_file(&zip_path)?;

    // npm install
    let node = dir.join("node").join("node.exe");
    let npm = dir.join("node").join("npm.cmd");
    if node.exists() {
        println!("  npm install...");
        Command::new(&npm)
            .arg("install")
            .arg("--production")
            .current_dir(&ruflo_dir)
            .output()?;
    }

    Ok(())
}

async fn install_python(dir: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let py_dir = dir.join("python-embed");
    std::fs::create_dir_all(&py_dir)?;

    let url = "https://www.python.org/ftp/python/3.12.8/python-3.12.8-embed-amd64.zip";
    let zip_path = dir.join("python.zip");

    println!("  Downloading Python...");
    let resp = reqwest::blocking::get(url)?;
    std::fs::write(&zip_path, resp.bytes()?)?;

    let file = std::fs::File::open(&zip_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    archive.extract(&py_dir)?;
    std::fs::remove_file(&zip_path)?;

    Ok(())
}

async fn install_parallax(dir: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let parallax_dir = dir.join("parallax-cluster");

    let vendor_zip = include_bytes!("../../vendor/parallax-cluster.zip");
    let zip_path = dir.join("parallax-cluster.zip");
    std::fs::write(&zip_path, vendor_zip)?;

    let file = std::fs::File::open(&zip_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    std::fs::create_dir_all(&parallax_dir)?;
    archive.extract(&parallax_dir)?;
    std::fs::remove_file(&zip_path)?;

    // pip install
    let python = dir.join("python-embed").join("python.exe");
    if python.exists() {
        println!("  pip install -e ...");
        Command::new(&python)
            .args(["-m", "pip", "install", "-e", "."])
            .current_dir(&parallax_dir)
            .output()?;
    }

    Ok(())
}
