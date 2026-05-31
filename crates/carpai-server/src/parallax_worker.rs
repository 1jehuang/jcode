//! Parallax Worker — 纯算力节点，不存模型，接收 Master 下发的层执行推理
//!
//! 网吧机器角色：
//!   1. 启动 → 注册到 Master
//!   2. 接收 Master 分配的模型层（GGUF 层分片）
//!   3. 执行层推理
//!   4. 返回激活给 Master 聚合
//!
//! 零磁盘占用 — 模型层从 Master 流式加载到内存。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{info, warn, error};

/// Parallax Worker 配置
#[derive(Debug, Clone)]
pub struct ParallaxWorkerConfig {
    /// Master 地址 (办公室主机)
    pub master_addr: String,
    /// Worker 监听端口
    pub port: u16,
    /// 最大可用内存 (GB)
    pub max_memory_gb: f64,
    /// 心跳间隔
    pub heartbeat_secs: u64,
    /// 最大并发推理请求
    pub max_concurrent: u32,
    /// 模式：always-on (常驻) / opportunistic (空闲时)
    pub mode: WorkerMode,
}

/// Worker 模式
#[derive(Debug, Clone, PartialEq)]
pub enum WorkerMode {
    /// 常驻 — 网吧机器，始终在线
    AlwaysOn,
    /// 机会主义 — 笔记本，空闲时接受推理
    Opportunistic,
}

/// Worker 状态
#[derive(Debug, Clone)]
pub struct WorkerStatus {
    pub worker_id: String,
    pub online: bool,
    pub memory_used_gb: f64,
    pub memory_total_gb: f64,
    pub current_tasks: u32,
    pub total_completed: u64,
    pub avg_latency_ms: f64,
}

/// Parallax Worker — 网吧纯算力节点
pub struct ParallaxWorker {
    config: ParallaxWorkerConfig,
    status: Arc<RwLock<WorkerStatus>>,
    /// 当前加载的模型层（从 Master 接收）
    loaded_layers: Arc<RwLock<Vec<LayerShard>>>,
}

/// Master 下发的模型层分片
#[derive(Debug, Clone)]
pub struct LayerShard {
    pub layer_index: u32,
    /// GGUF 格式的层权重（从 Master 流式传输）
    pub weights: Vec<u8>,
    /// 层类型：attention / ffn / norm
    pub layer_type: LayerType,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LayerType {
    Attention,
    FeedForward,
    LayerNorm,
}

impl ParallaxWorker {
    pub fn new(config: ParallaxWorkerConfig) -> Self {
        Self {
            config: config.clone(),
            status: Arc::new(RwLock::new(WorkerStatus {
                worker_id: format!("worker-{}", uuid::Uuid::new_v4()),
                online: false,
                memory_used_gb: 0.0,
                memory_total_gb: config.max_memory_gb,
                current_tasks: 0,
                total_completed: 0,
                avg_latency_ms: 0.0,
            })),
            loaded_layers: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// 启动 Worker — 注册到 Master + 启动心跳 + 等待任务
    pub async fn run(&self) -> Result<(), Box<dyn std::error::Error>> {
        info!("🚀 Parallax Worker 启动中...");
        info!("   模式: {:?}", self.config.mode);
        info!("   最大内存: {}GB", self.config.max_memory_gb);
        info!("   Master: {}", self.config.master_addr);

        // 1. 注册到 Master
        self.register_with_master().await?;

        // 2. 启动心跳循环
        let status = self.status.clone();
        let master = self.config.master_addr.clone();
        let heartbeat = self.config.heartbeat_secs;
        let layers = self.loaded_layers.clone();

        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(heartbeat)).await;
                let s = status.read().await;
                // 发送心跳给 Master
                let _ = send_heartbeat(&master, &s.worker_id, s.current_tasks, s.memory_used_gb).await;
            }
        });

        // 3. 接收 Master 的层分配
        self.receive_layers_loop().await?;

        // 4. 执行推理循环
        self.inference_loop().await?;

        Ok(())
    }

    /// 注册到 Master
    async fn register_with_master(&self) -> Result<(), Box<dyn std::error::Error>> {
        let mut status = self.status.write().await;
        let body = serde_json::json!({
            "worker_id": status.worker_id,
            "memory_gb": self.config.max_memory_gb,
            "cpu_cores": num_cpus::get_physical(),
            "mode": format!("{:?}", self.config.mode),
            "port": self.config.port,
        });

        let url = format!("{}/parallax/register", self.config.master_addr);
        let client = reqwest::Client::new();
        let resp = client.post(&url).json(&body).send().await?;

        if resp.status().is_success() {
            status.online = true;
            info!("✅ 已注册到 Master: {}", self.config.master_addr);
            Ok(())
        } else {
            Err(format!("注册失败: HTTP {}", resp.status()).into())
        }
    }

    /// 从 Master 接收模型层分配（流式加载 GGUF 分片）
    async fn receive_layers_loop(&self) -> Result<(), Box<dyn std::error::Error>> {
        let status = self.status.read().await;
        let url = format!(
            "{}/parallax/layers?worker_id={}&memory_gb={}",
            self.config.master_addr, status.worker_id, self.config.max_memory_gb
        );
        drop(status);

        info!("等待 Master 分配模型层...");
        let client = reqwest::Client::new();
        let resp = client.get(&url).send().await?;

        if resp.status().is_success() {
            let layer_data: Vec<serde_json::Value> = resp.json().await?;
            let mut layers = self.loaded_layers.write().await;
            let mut status = self.status.write().await;

            for item in &layer_data {
                let shard = LayerShard {
                    layer_index: item["layer_index"].as_u64().unwrap_or(0) as u32,
                    weights: vec![], // 实际权重通过流式传输
                    layer_type: match item["type"].as_str().unwrap_or("attention") {
                        "ffn" => LayerType::FeedForward,
                        "norm" => LayerType::LayerNorm,
                        _ => LayerType::Attention,
                    },
                };
                layers.push(shard);
            }

            status.memory_used_gb = layers.len() as f64 * 0.5; // 约 500MB/层
            info!(
                "✅ 接收到 {} 个模型层 (总内存: {:.1}GB)",
                layers.len(),
                status.memory_used_gb
            );
        } else {
            warn!("等待层分配中（no layers assigned yet）");
        }

        Ok(())
    }

    /// 推理循环 — 处理 Master 下发的推理请求
    async fn inference_loop(&self) -> Result<(), Box<dyn std::error::Error>> {
        // 启动 gRPC 服务端接收 Master 的推理请求
        let addr: SocketAddr = format!("0.0.0.0:{}", self.config.port).parse()?;
        info!("🔌 推理服务监听: {}", addr);

        // 占位：实际实现需要 llama.cpp RPC 或 ggml 后端
        // Worker 接收 gRPC 请求：
        //   ┌─ 输入 token embedding (从上一层的 Worker)
        //   ├─ 本机的层推理 (attention + FFN)
        //   └─ 输出激活传给下一层 Worker 或返回 Master
        info!("📡 推理循环已启动，等待 Master 下发任务...");

        // 保持运行
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }
}

/// 心跳上报
async fn send_heartbeat(
    master_addr: &str,
    worker_id: &str,
    current_tasks: u32,
    memory_used_gb: f64,
) -> Result<(), Box<dyn std::error::Error>> {
    let url = format!("{}/parallax/heartbeat", master_addr);
    let body = serde_json::json!({
        "worker_id": worker_id,
        "current_tasks": current_tasks,
        "memory_used_gb": memory_used_gb,
        "timestamp": chrono::Utc::now().to_rfc3339(),
    });

    let client = reqwest::Client::new();
    let _ = client.post(&url).json(&body).timeout(Duration::from_secs(5)).send().await?;
    Ok(())
}
