//! 智能模型管理器
//! 根据系统内存大小和使用场景动态选择和加载模型

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 模型类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModelType {
    /// TinyLlama 1.1B - 轻量模型
    TinyLlama,
    /// Qwen3.5-4B - 中等模型
    Qwen3_5_4B,
    /// Qwen3.5-9B - 大型模型
    Qwen3_5_9B,
    /// Qwen3.6-27B - 超大模型
    Qwen3_6_27B,
    /// GLM-5.1
    Glm5_1,
    /// DeepSeek V4 Flash
    DeepSeekV4Flash,
}

impl ModelType {
    /// 获取模型所需的最低内存（GB）
    pub fn required_memory_gb(&self) -> f64 {
        match self {
            ModelType::TinyLlama => 1.0,
            ModelType::Qwen3_5_4B => 4.0,
            ModelType::Qwen3_5_9B => 8.0,
            ModelType::Qwen3_6_27B => 24.0,
            ModelType::Glm5_1 => 16.0,
            ModelType::DeepSeekV4Flash => 20.0,
        }
    }

    /// 获取模型显示名称
    pub fn display_name(&self) -> &'static str {
        match self {
            ModelType::TinyLlama => "TinyLlama 1.1B",
            ModelType::Qwen3_5_4B => "Qwen3.5-4B",
            ModelType::Qwen3_5_9B => "Qwen3.5-9B",
            ModelType::Qwen3_6_27B => "Qwen3.6-27B",
            ModelType::Glm5_1 => "GLM-5.1",
            ModelType::DeepSeekV4Flash => "DeepSeek V4 Flash",
        }
    }
}

/// 系统内存信息
#[derive(Debug, Clone)]
pub struct SystemMemory {
    /// 总内存（GB）
    pub total_gb: f64,
    /// 可用内存（GB）
    pub available_gb: f64,
}

/// 模型加载状态
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelStatus {
    /// 模型未加载
    Unloaded,
    /// 模型正在加载
    Loading,
    /// 模型已加载并可用
    Loaded,
    /// 模型加载失败
    Failed,
}

/// 单个模型的运行时信息
#[derive(Debug, Clone)]
pub struct ModelRuntime {
    pub model_type: ModelType,
    pub status: ModelStatus,
    pub last_used: Option<Instant>,
    pub load_count: u64,
    pub config: ModelConfig,
}

/// 模型配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub port: u16,
    pub model_name: String,
    pub api_url: String,
    pub api_key: Option<String>,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            port: 8080,
            model_name: "default".to_string(),
            api_url: "http://localhost:8080".to_string(),
            api_key: None,
        }
    }
}

/// 部署模式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentMode {
    /// 单机版
    Standalone,
    /// 服务端版
    Server,
}

/// 智能模型管理器
pub struct ModelManager {
    /// 部署模式
    mode: DeploymentMode,
    /// 系统内存信息
    system_memory: SystemMemory,
    /// 已加载的模型
    loaded_models: Vec<ModelRuntime>,
    /// 访问统计
    access_stats: std::collections::HashMap<ModelType, u64>,
    /// 上一次访问时间
    last_access: std::collections::HashMap<ModelType, Instant>,
}

impl ModelManager {
    /// 创建新的模型管理器
    pub fn new(mode: DeploymentMode) -> Result<Self> {
        let system_memory = Self::detect_system_memory()?;
        Ok(Self {
            mode,
            system_memory,
            loaded_models: Vec::new(),
            access_stats: std::collections::HashMap::new(),
            last_access: std::collections::HashMap::new(),
        })
    }

    /// 检测系统内存
    fn detect_system_memory() -> Result<SystemMemory> {
        let total_gb = Self::get_total_memory_gb()?;
        let available_gb = Self::get_available_memory_gb()?;

        tracing::info!(
            "系统内存检测 - 总内存: {:.1}GB, 可用: {:.1}GB",
            total_gb,
            available_gb
        );

        Ok(SystemMemory {
            total_gb,
            available_gb,
        })
    }

    /// 获取总系统内存
    #[cfg(not(target_os = "windows"))]
    fn get_total_memory_gb() -> Result<f64> {
        use sysinfo::{System, SystemExt};
        let mut sys = System::new_all();
        sys.refresh_all();
        Ok(sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0))
    }

    /// 获取总系统内存 (Windows)
    #[cfg(target_os = "windows")]
    fn get_total_memory_gb() -> Result<f64> {
        use sysinfo::{System, SystemExt};
        let mut sys = System::new_all();
        sys.refresh_all();
        Ok(sys.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0))
    }

    /// 获取可用内存
    #[cfg(not(target_os = "windows"))]
    fn get_available_memory_gb() -> Result<f64> {
        use sysinfo::{System, SystemExt};
        let mut sys = System::new_all();
        sys.refresh_all();
        Ok(sys.available_memory() as f64 / (1024.0 * 1024.0 * 1024.0))
    }

    /// 获取可用内存 (Windows)
    #[cfg(target_os = "windows")]
    fn get_available_memory_gb() -> Result<f64> {
        use sysinfo::{System, SystemExt};
        let mut sys = System::new_all();
        sys.refresh_all();
        Ok(sys.available_memory() as f64 / (1024.0 * 1024.0 * 1024.0))
    }

    /// 初始化模型（根据内存自动选择策略）
    pub fn initialize(&mut self) -> Result<()> {
        tracing::info!("初始化模型管理器 - 部署模式: {:?}", self.mode);
        tracing::info!("系统总内存: {:.1}GB", self.system_memory.total_gb);

        let models_to_load = self.get_initial_model_strategy();

        tracing::info!("推荐初始加载的模型: {:?}", models_to_load);

        for model_type in models_to_load {
            self.load_model(model_type)?;
        }

        Ok(())
    }

    /// 根据内存获取初始模型策略
    fn get_initial_model_strategy(&self) -> Vec<ModelType> {
        match self.mode {
            DeploymentMode::Standalone => self.get_standalone_strategy(),
            DeploymentMode::Server => self.get_server_strategy(),
        }
    }

    /// 单机版策略
    fn get_standalone_strategy(&self) -> Vec<ModelType> {
        let memory = self.system_memory.total_gb;
        
        if memory < 8.0 {
            // <8G：TinyLlama/Qwen3.5-4B 轮流加载
            tracing::info!("策略: <8G - 轮流加载 TinyLlama/Qwen3.5-4B");
            vec![ModelType::TinyLlama]  // 默认先加载轻量模型
        } else if memory < 16.0 {
            // <16G：TinyLlama/Qwen3.5-4B 同时加载；Qwen3.5-9B单独加载
            tracing::info!("策略: <16G - 同时加载 TinyLlama/Qwen3.5-4B");
            vec![ModelType::TinyLlama, ModelType::Qwen3_5_4B]
        } else if memory < 32.0 {
            // <32G：TinyLlama/Qwen3.5-4B/Qwen3.5-9B
            tracing::info!("策略: <32G - 同时加载多个模型");
            vec![ModelType::TinyLlama, ModelType::Qwen3_5_4B, ModelType::Qwen3_5_9B]
        } else {
            // >=32G：全部可用模型
            tracing::info!("策略: >=32G - 加载完整模型组");
            vec![ModelType::TinyLlama, ModelType::Qwen3_5_4B, ModelType::Qwen3_5_9B, ModelType::Qwen3_6_27B]
        }
    }

    /// 服务端策略
    fn get_server_strategy(&self) -> Vec<ModelType> {
        let memory = self.system_memory.total_gb;
        
        if memory < 16.0 {
            vec![ModelType::TinyLlama, ModelType::Qwen3_5_4B]
        } else if memory < 32.0 {
            vec![ModelType::TinyLlama, ModelType::Qwen3_5_4B, ModelType::Qwen3_5_9B, ModelType::Glm5_1]
        } else {
            vec![ModelType::TinyLlama, ModelType::Qwen3_5_4B, ModelType::Qwen3_5_9B, ModelType::Qwen3_6_27B, ModelType::Glm5_1, ModelType::DeepSeekV4Flash]
        }
    }

    /// 加载指定模型
    fn load_model(&mut self, model_type: ModelType) -> Result<()> {
        tracing::info!("正在加载模型: {}", model_type.display_name());

        let config = self.get_model_config(model_type)?;

        let runtime = ModelRuntime {
            model_type,
            status: ModelStatus::Loading,
            last_used: None,
            load_count: 1,
            config,
        };

        self.loaded_models.push(runtime);

        // 这里是占位符 - 实际项目中，这里应该启动 llama.cpp 服务器进程
        // 对于当前实现，我们标记为已加载
        if let Some(runtime) = self.loaded_models.last_mut() {
            runtime.status = ModelStatus::Loaded;
            tracing::info!("模型加载成功: {}", model_type.display_name());
        }

        Ok(())
    }

    /// 获取模型配置
    fn get_model_config(&self, model_type: ModelType) -> Result<ModelConfig> {
        let (port, model_name, api_url) = match model_type {
            ModelType::TinyLlama => (
                std::env::var("TINYLLAMA_PORT").unwrap_or_else(|_| "8081".to_string()).parse()?,
                std::env::var("TINYLLAMA_MODEL").unwrap_or_else(|_| "TinyLlama-1.1B-Chat-v1.0-GGUF".to_string()),
                std::env::var("TINYLLAMA_API_URL").unwrap_or_else(|_| "http://localhost:8081/v1".to_string()),
            ),
            ModelType::Qwen3_5_4B => (
                std::env::var("LLAMACPP_PORT").unwrap_or_else(|_| "8080".to_string()).parse()?,
                std::env::var("LLAMACPP_MODEL").unwrap_or_else(|_| "Qwen3.5-4B-GGUF".to_string()),
                std::env::var("LLAMACPP_API_URL").unwrap_or_else(|_| "http://localhost:8080/v1".to_string()),
            ),
            ModelType::Qwen3_5_9B => (
                std::env::var("QWEN3_5_9B_PORT").unwrap_or_else(|_| "8082".to_string()).parse()?,
                std::env::var("QWEN3_5_9B_MODEL").unwrap_or_else(|_| "Qwen3.5-9B-GGUF".to_string()),
                std::env::var("QWEN3_5_9B_API_URL").unwrap_or_else(|_| "http://localhost:8082/v1".to_string()),
            ),
            ModelType::Qwen3_6_27B => (
                std::env::var("QWEN3_6_27B_PORT").unwrap_or_else(|_| "8083".to_string()).parse()?,
                std::env::var("QWEN3_6_27B_MODEL").unwrap_or_else(|_| "Qwen3.6-27B-GGUF".to_string()),
                std::env::var("QWEN3_6_27B_API_URL").unwrap_or_else(|_| "http://localhost:8083/v1".to_string()),
            ),
            ModelType::Glm5_1 => (
                std::env::var("GLM5_1_PORT").unwrap_or_else(|_| "8084".to_string()).parse()?,
                std::env::var("GLM5_1_MODEL").unwrap_or_else(|_| "GLM-5.1-GGUF".to_string()),
                std::env::var("GLM5_1_API_URL").unwrap_or_else(|_| "http://localhost:8084/v1".to_string()),
            ),
            ModelType::DeepSeekV4Flash => (
                std::env::var("DEEPSEEK_PORT").unwrap_or_else(|_| "8085".to_string()).parse()?,
                std::env::var("DEEPSEEK_MODEL").unwrap_or_else(|_| "deepseek-v4-flash".to_string()),
                std::env::var("DEEPSEEK_API_URL").unwrap_or_else(|_| "http://localhost:8085/v1".to_string()),
            ),
        };

        Ok(ModelConfig {
            port,
            model_name,
            api_url,
            api_key: None,
        })
    }

    /// 获取适合当前任务的模型
    pub fn get_model_for_task(&mut self, task_complexity: TaskComplexity) -> Option<ModelRuntime> {
        self.update_access_stats();

        let candidates = match task_complexity {
            TaskComplexity::Light => vec![ModelType::TinyLlama, ModelType::Qwen3_5_4B],
            TaskComplexity::Medium => vec![ModelType::Qwen3_5_4B, ModelType::Qwen3_5_9B, ModelType::TinyLlama],
            TaskComplexity::Complex => vec![
                ModelType::Qwen3_5_9B,
                ModelType::Qwen3_6_27B,
                ModelType::Glm5_1,
                ModelType::DeepSeekV4Flash,
                ModelType::Qwen3_5_4B,
            ],
        };

        for &model_type in &candidates {
            if let Some(runtime) = self.get_loaded_model(model_type) {
                self.record_access(model_type);
                return Some(runtime.clone());
            }
        }

        // 如果没有可用模型，尝试动态加载
        if let Some(&model_type) = candidates.first() {
            if let Ok(()) = self.load_model(model_type) {
                self.record_access(model_type);
                return self.get_loaded_model(model_type).cloned();
            }
        }

        None
    }

    /// 获取已加载的模型
    fn get_loaded_model(&self, model_type: ModelType) -> Option<&ModelRuntime> {
        self.loaded_models
            .iter()
            .find(|m| m.model_type == model_type && m.status == ModelStatus::Loaded)
    }

    /// 记录模型访问
    fn record_access(&mut self, model_type: ModelType) {
        *self.access_stats.entry(model_type).or_insert(0) += 1;
        self.last_access.insert(model_type, Instant::now());
    }

    /// 更新访问统计和动态调整
    fn update_access_stats(&mut self) {
        // 服务端模式下，根据访问统计动态调整已加载模型
        if self.mode == DeploymentMode::Server {
            self.adjust_loaded_models();
        }
    }

    /// 动态调整已加载模型（服务端模式）
    fn adjust_loaded_models(&mut self) {
        // 简单的LRU策略 - 移除长期未使用的模型
        let now = Instant::now();
        let max_unused_duration = Duration::from_secs(3600); // 1小时
        
        let mut models_to_unload = Vec::new();
        
        for (idx, model) in self.loaded_models.iter().enumerate() {
            if let Some(last_used) = model.last_used {
                if now.duration_since(last_used) > max_unused_duration {
                    models_to_unload.push(idx);
                }
            }
        }
        
        for &idx in models_to_unload.iter().rev() {
            let model = self.loaded_models.remove(idx);
            tracing::info!("卸载未使用的模型: {}", model.model_type.display_name());
        }
    }

    /// 获取模型状态报告
    pub fn get_status_report(&self) -> ModelStatusReport {
        ModelStatusReport {
            deployment_mode: format!("{:?}", self.mode),
            total_memory_gb: self.system_memory.total_gb,
            available_memory_gb: self.system_memory.available_gb,
            loaded_models: self
                .loaded_models
                .iter()
                .map(|m| {
                    (
                        m.model_type.display_name().to_string(),
                        format!("{:?}", m.status),
                    )
                })
                .collect(),
            access_stats: self
                .access_stats
                .iter()
                .map(|(m, c)| (m.display_name().to_string(), *c))
                .collect(),
        }
    }
}

/// 任务复杂度
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskComplexity {
    /// 轻量级任务：摘要、验证、简单问答
    Light,
    /// 中等任务：代码补全、简单生成
    Medium,
    /// 复杂任务：创意代码生成、复杂推理
    Complex,
}

/// 模型状态报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelStatusReport {
    pub deployment_mode: String,
    pub total_memory_gb: f64,
    pub available_memory_gb: f64,
    pub loaded_models: Vec<(String, String)>,
    pub access_stats: Vec<(String, u64)>,
}
