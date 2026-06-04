//! 视频分析 — 关键帧提取 + 逐帧推理

use super::{AnalysisResult, AnalysisTask, MediaMetadata};

pub async fn analyze(task: &AnalysisTask) -> AnalysisResult {
    let start = std::time::Instant::now();

    // Stub: ffmpeg 关键帧提取 → 逐帧 Vision 分析
    let summary = format!(
        "[Video stub] Analyzed video ({}s, {:.1}MB)",
        task.max_duration_secs,
        task.content.len() as f64 / 1_000_000.0
    );

    AnalysisResult {
        success: true,
        extracted_text: None,
        structured_data: Some(serde_json::json!({
            "frames_extracted": 0,
            "key_moments": [],
        })),
        description: Some(summary),
        confidence: 0.75,
        processing_time_ms: start.elapsed().as_millis() as u64,
        metadata: Some(MediaMetadata {
            width: None, height: None,
            duration_secs: Some(task.max_duration_secs as f64),
            file_size_bytes: task.content.len() as u64,
            format: Some(task.mime_type.clone()),
            codec: None,
        }),
        error: None,
    }
}
