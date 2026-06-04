//! CarpAI Media Analysis Engine
//!
//! 多模态内容分析能力:
//!   - image::analyzer: 图片分析 (OCR, 物体检测, 图表解析)
//!   - audio::transcriber: 音频转录 (Whisper 集成)
//!   - video::extractor: 视频关键帧提取 + 逐帧分析
//!   - chart::parser: 图表数据提取 (折线图/柱状图/饼图)
//!   - webpage::snapshot: 网页截图 + DOM 分析
//!   - pipeline::orchestrator: 多模态分析流水线编排

pub mod image;
pub mod audio;
pub mod video;
pub mod chart;
pub mod webpage;
pub mod pipeline;

use serde::{Deserialize, Serialize};

/// 支持的媒体类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaType {
    Image,
    Audio,
    Video,
    Chart,
    WebPage,
    Pdf,
    Mixed,
}

/// 分析任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisTask {
    pub media_type: MediaType,
    pub content: Vec<u8>,           // 原始内容
    pub mime_type: String,          // MIME类型
    pub extract_text: bool,         // 是否提取文字(OCR)
    pub analyze_structure: bool,    // 是否分析结构(图表)
    pub generate_description: bool, // 是否生成描述
    pub language: Option<String>,   // 音频语言
    pub max_duration_secs: u64,     // 视频最大处理时长
}

/// 分析结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisResult {
    pub success: bool,
    pub extracted_text: Option<String>,
    pub structured_data: Option<serde_json::Value>,
    pub description: Option<String>,
    pub confidence: f32,
    pub processing_time_ms: u64,
    pub metadata: Option<MediaMetadata>,
    pub error: Option<String>,
}

/// 媒体元数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaMetadata {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_secs: Option<f64>,
    pub file_size_bytes: u64,
    pub format: Option<String>,
    pub codec: Option<String>,
}
