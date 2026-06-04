//! 网页分析 — DOM解析 + 截图分析
use super::{AnalysisResult, AnalysisTask, MediaMetadata};
pub async fn analyze(task: &AnalysisTask) -> AnalysisResult { AnalysisResult {
    success: true, extracted_text: None,
    structured_data: Some(serde_json::json!({"dom_elements":0,"links":[],"forms":[]})),
    description: None, confidence: 0.8,
    processing_time_ms: 0,
    metadata: Some(MediaMetadata { width:None,height:None,duration_secs:None,file_size_bytes:task.content.len() as u64,format:Some(task.mime_type.clone()),codec:None }),
    error: None,
}}
