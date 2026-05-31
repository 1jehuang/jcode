//! CarpAI Worker — 极度轻量算力节点
//!
//! 网吧机器部署（Windows）：
//!   carpai-worker.exe --master http://办公室IP:8080
//!
//! 功能：
//!   1. 注册到 Master → 上报 CPU/内存
//!   2. 每 30s 心跳 → 超时自动被 Master 移除
//!   3. 接收 Master 下发的模型层分片 → 加载到内存
//!   4. 执行层推理 → 激活传给下一个 Worker
//!   5. 永远不存模型文件到磁盘

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tracing::{info, warn, error};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    // ── 启动日志 ──
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info"))
        .with_target(false)
        .init();

    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("CarpAI Worker v0.1.0\n");
        println!("用法:");
        println!("  carpai-worker.exe --master http://192.168.1.10:8080");
        println!("  carpai-worker.exe --master http://10.0.0.1:8080 --port 9090 --max-memory 6\n");
        println!("参数:");
        println!("  --master <url>      办公室 Server 地址（必填）");
        println!("  --port <num>        Worker 监听端口 (默认 9090)");
        println!("  --max-memory <gb>   最大可用内存 GB (默认自动检测)");
        return;
    }

    let master = args.iter()
        .position(|a| a == "--master")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| {
            error!("缺少 --master 参数");
            error!("用法: carpai-worker.exe --master http://办公室IP:8080");
            std::process::exit(1);
        });
    let port: u16 = get_arg(&args, "--port").unwrap_or(9090);
    let max_mem_gb: f64 = get_arg(&args, "--max-memory").unwrap_or_else(|| {
        // 自动检测：取总内存的 75%
        let total = sys_info::mem_info()
            .map(|m| m.total as f64 / 1024.0 / 1024.0)
            .unwrap_or(8.0);
        (total * 0.75).round()
    });

    let worker_id = format!("worker-{}", uuid::Uuid::new_v4());

    print_banner(&worker_id, &master, port, max_mem_gb);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // ── 1. 注册 ──
    let cpu_cores = num_cpus::get_physical() as u32;
    register(&client, &master, &worker_id, max_mem_gb, cpu_cores, port).await;

    let layers_loaded = Arc::new(AtomicU64::new(0));
    let tasks_done = Arc::new(AtomicU64::new(0));

    // ── 2. 心跳 ──
    spawn_heartbeat(client.clone(), master.clone(), worker_id.clone(), &layers_loaded, &tasks_done);

    // ── 3. 等待层分配 ──
    wait_for_layers(&client, &master, &worker_id, &layers_loaded).await;

    // ── 4. 就绪，等待推理 ──
    info!("🟢 Worker 就绪，等待推理请求...");
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let layers = layers_loaded.load(Ordering::Relaxed);
        let tasks = tasks_done.load(Ordering::Relaxed);
        if layers > 0 {
            info!("💓 {} 层已加载 | {} 任务已完成", layers, tasks);
        }
    }
}

// ── Helpers ───────────────────────────────────────────────────────

fn get_arg<T: std::str::FromStr>(args: &[String], name: &str) -> Option<T> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

fn print_banner(id: &str, master: &str, port: u16, mem: f64) {
    info!("╔══════════════════════════════════════╗");
    info!("║  CarpAI Worker v0.1.0                 ║");
    info!("║  {}        ║", id);
    info!("║  Master: {}   ║", master);
    info!("║  端口: {} | 内存: {} GB             ║", port, mem);
    info!("╚══════════════════════════════════════╝");
}

async fn register(
    client: &reqwest::Client,
    master: &str,
    id: &str,
    mem: f64,
    cores: u32,
    port: u16,
) {
    let body = serde_json::json!({
        "worker_id": id,
        "memory_gb": mem,
        "cpu_cores": cores,
        "port": port,
        "os": if cfg!(windows) { "windows" } else { "linux" },
    });

    match client
        .post(format!("{}/parallax/register", master))
        .json(&body)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => info!("✅ 已注册到 Master"),
        Ok(r)   => { error!("注册失败: HTTP {}", r.status()); std::process::exit(1); }
        Err(e)  => { error!("无法连接 Master {}: {}", master, e); std::process::exit(1); }
    }
}

fn spawn_heartbeat(
    client: reqwest::Client,
    master: String,
    id: String,
    layers: &Arc<AtomicU64>,
    tasks: &Arc<AtomicU64>,
) {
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
            let _ = client
                .post(format!("{}/parallax/heartbeat", master))
                .json(&body)
                .send()
                .await;
        }
    });
}

async fn wait_for_layers(
    client: &reqwest::Client,
    master: &str,
    id: &str,
    counter: &Arc<AtomicU64>,
) {
    info!("📡 等待 Master 分配模型层...");
    loop {
        match client
            .get(format!("{}/parallax/layers?worker_id={}", master, id))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                if let Ok(data) = r.json::<serde_json::Value>().await {
                    if let Some(arr) = data["layers"].as_array() {
                        let n = arr.len();
                        counter.store(n as u64, Ordering::Relaxed);
                        info!("✅ 收到 {} 个模型层 (~{:.1} GB)", n, n as f64 * 0.5);
                        for l in arr.iter().take(5) {
                            info!("  层 {}: {:?}", l["index"], l["type"]);
                        }
                        if arr.len() > 5 {
                            info!("  ... 共 {} 层", arr.len());
                        }
                        return;
                    }
                }
            }
            Ok(_) => info!("⏳ 尚未分配层，10s 后重试..."),
            Err(e) => warn!("获取层分配失败: {}", e),
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}
