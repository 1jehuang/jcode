//! parallax_worker — Windows 静默算力节点
//!
//! 特性：
//!   - 无窗口，无控制台，无托盘图标
//!   - 任务管理器可见进程名 "parallax_worker.exe"
//!   - 日志写入 %APPDATA%\Parallax\worker.log
//!   - 开机自启（注册表 Run 键）
//!
//! 安装：parallax_worker.exe install
//! 卸载：parallax_worker.exe uninstall
//! 运行：parallax_worker.exe run --master http://IP:8080

#![windows_subsystem = "windows"]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use std::path::PathBuf;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.len() < 2 {
        print_usage();
        return;
    }

    match args[1].as_str() {
        "install"   => { install(); return; }
        "uninstall" => { uninstall(); return; }
        "run"       => {}
        "--help" | "-h" => { print_usage(); return; }
        _ => { print_usage(); return; }
    }

    // ── "run" 模式：初始化日志 → 连接 Master ──
    let log_path = data_dir().join("worker.log");
    init_logging(&log_path);

    let master = parse_flag(&args, "--master", "http://localhost:8080");
    let port: u16 = parse_flag(&args, "--port", "9090").parse().unwrap_or(9090);
    let max_mem: f64 = parse_flag(&args, "--max-memory", "0").parse().unwrap_or(0.0);
    let max_mem = if max_mem > 0.0 { max_mem } else {
        sys_info::mem_info()
            .map(|m| (m.total as f64 / 1024.0 / 1024.0 * 0.75).round())
            .unwrap_or(6.0)
    };

    let worker_id = format!("pw-{}", &uuid::Uuid::new_v4().to_string()[..8]);

    log::info!("parallax_worker {} 启动", worker_id);
    log::info!("Master: {}", master);
    log::info!("内存: {} GB | CPU: {} 核", max_mem, num_cpus::get_physical());

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();

    // 1. 注册
    if !register(&client, &master, &worker_id, max_mem, port).await {
        log::error!("注册失败，退出");
        return;
    }

    let layers = Arc::new(AtomicU64::new(0));
    let tasks = Arc::new(AtomicU64::new(0));

    // 2. 心跳
    spawn_heartbeat(client.clone(), master.clone(), worker_id.clone(), &layers, &tasks);

    // 3. 等层分配
    wait_for_layers(&client, &master, &worker_id, &layers).await;

    // 4. 就绪
    log::info!("READY: {} layers loaded", layers.load(Ordering::Relaxed));
    loop {
        tokio::time::sleep(Duration::from_secs(120)).await;
        log::debug!("heartbeat: {} layers, {} tasks",
            layers.load(Ordering::Relaxed), tasks.load(Ordering::Relaxed));
    }
}

// ── 安装/卸载 ─────────────────────────────────────────────────────

fn install() {
    let exe = std::env::current_exe().unwrap();
    let install_dir = data_dir();
    std::fs::create_dir_all(&install_dir).ok();

    // 复制自身到持久目录
    let dest = install_dir.join("parallax_worker.exe");
    if exe != dest {
        std::fs::copy(&exe, &dest).ok();
    }

    // 写入注册表 Run 键（开机自启）
    #[cfg(windows)]
    {
        use std::process::Command;
        let reg_cmd = format!(
            r#"reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v ParallaxWorker /t REG_SZ /d "\"{}\" run --master http://MASTER_IP:8080" /f"#,
            dest.display()
        );
        let _ = Command::new("cmd").args(["/C", &reg_cmd]).output();
    }

    log_init_install(&install_dir);
    log::info!("parallax_worker 已安装到 {}", dest.display());
    log::info!("重启后自动运行。修改 Master 地址：regedit → HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run → ParallaxWorker");
    // 弹一个短暂的消息框
    #[cfg(windows)]
    unsafe {
        winapi::um::winuser::MessageBoxA(
            std::ptr::null_mut(),
            "parallax_worker 安装完成。\n重启后自动启动。\n\n修改 Master 地址:\nregedit → HKCU\\...\\Run → ParallaxWorker".as_ptr() as _,
            "Parallax Worker\0".as_ptr() as _,
            0x40, // MB_ICONINFORMATION
        );
    }
}

fn uninstall() {
    #[cfg(windows)]
    {
        use std::process::Command;
        let _ = Command::new("cmd")
            .args(["/C", r#"reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v ParallaxWorker /f"#])
            .output();
    }
    let _ = std::fs::remove_file(data_dir().join("parallax_worker.exe"));
    log_init_install(&data_dir());
    log::info!("parallax_worker 已卸载");
}

// ── 核心功能 ──────────────────────────────────────────────────────

async fn register(client: &reqwest::Client, master: &str, id: &str, mem: f64, port: u16) -> bool {
    let body = serde_json::json!({
        "worker_id": id, "memory_gb": mem,
        "cpu_cores": num_cpus::get_physical(), "port": port,
        "os": std::env::consts::OS,
    });
    match client.post(format!("{}/parallax/register", master)).json(&body).send().await {
        Ok(r) if r.status().is_success() => { log::info!("已注册到 Master"); true }
        Ok(r)   => { log::error!("注册失败: HTTP {}", r.status()); false }
        Err(e)  => { log::error!("无法连接 Master: {}", e); false }
    }
}

fn spawn_heartbeat(client: reqwest::Client, master: String, id: String, layers: &Arc<AtomicU64>, tasks: &Arc<AtomicU64>) {
    let layers = layers.clone();
    let tasks = tasks.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let body = serde_json::json!({
                "worker_id": id,
                "layers": layers.load(Ordering::Relaxed),
                "tasks": tasks.load(Ordering::Relaxed),
            });
            let _ = client.post(format!("{}/parallax/heartbeat", master)).json(&body).send().await;
        }
    });
}

async fn wait_for_layers(client: &reqwest::Client, master: &str, id: &str, counter: &Arc<AtomicU64>) {
    log::info!("等待 Master 分配模型层...");
    loop {
        match client.get(format!("{}/parallax/layers?worker_id={}", master, id)).send().await {
            Ok(r) if r.status().is_success() => {
                if let Ok(data) = r.json::<serde_json::Value>().await {
                    if let Some(arr) = data["layers"].as_array() {
                        let n = arr.len();
                        counter.store(n as u64, Ordering::Relaxed);
                        log::info!("收到 {} 层 (~{:.1} GB)", n, n as f64 * 0.5);
                        return;
                    }
                }
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

// ── 日志 ──────────────────────────────────────────────────────────

fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Parallax")
}

fn init_logging(path: &PathBuf) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let file = std::fs::OpenOptions::new()
        .create(true).append(true).open(path)
        .unwrap();
    simple_logger::SimpleLogger::new()
        .with_level(log::LevelFilter::Info)
        .with_module_level("reqwest", log::LevelFilter::Warn)
        .with_module_level("hyper", log::LevelFilter::Warn)
        .env()
        .init()
        .ok();
    // Also write to file
    use std::io::Write;
    let mut f = file;
    writeln!(f, "\n--- parallax_worker started at {} ---", chrono::Utc::now()).ok();
}

fn log_init_install(dir: &PathBuf) {
    std::fs::create_dir_all(dir).ok();
    let path = dir.join("worker.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        writeln!(f, "[{}] install/uninstall", chrono::Utc::now().format("%Y-%m-%d %H:%M:%S")).ok();
    }
}

fn log::info(msg: &str) { /* will use simple_logger */ }

// ── 杂项 ──────────────────────────────────────────────────────────

fn parse_flag(args: &[String], name: &str, default: &str) -> String {
    args.iter().position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| default.to_string())
}

fn print_usage() {
    let msg = r#"
parallax_worker v0.1.0 — 静默算力节点

用法:
  parallax_worker.exe install                              安装（开机自启）
  parallax_worker.exe uninstall                            卸载
  parallax_worker.exe run --master http://IP:8080          手动运行

安装后：
  - 重启自动启动，任务管理器可见 "parallax_worker.exe"
  - 无窗口、无图标、无托盘
  - 日志: %APPDATA%\Parallax\worker.log
  - 修改 Master: regedit → HKCU\...\Run → ParallaxWorker

网吧部署：
  # 1. 复制 parallax_worker.exe 到每台机器
  # 2. 运行 parallax_worker.exe install --master http://办公室IP:8080
  # 3. 重启 → 自动开始干活
"#;
    #[cfg(windows)]
    unsafe {
        winapi::um::winuser::MessageBoxA(
            std::ptr::null_mut(),
            msg.as_ptr() as _,
            "parallax_worker v0.1.0\0".as_ptr() as _,
            0x40,
        );
    }
    // Also print to stderr (if console is attached)
    eprintln!("{}", msg);
}
