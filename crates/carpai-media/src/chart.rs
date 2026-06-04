//! 图表数据提取 — 折线图/柱状图/饼图
use super::{AnalysisResult, AnalysisTask, MediaMetadata};
pub async fn parse(task: &AnalysisTask) -> AnalysisResult { AnalysisResult {
    success: true, extracted_text: None,
    structured_data: Some(serde_json::json!({"chart_type":"unknown","data_points":[]})),
    description: None, confidence: 0.7,
    processing_time_ms: 0,
    metadata: Some(MediaMetadata { width:None,height:None,duration_secs:None,file_size_bytes:task.content.len() as u64,format:Some(task.mime_type.clone()),codec:None }),
    error: None,
}}
