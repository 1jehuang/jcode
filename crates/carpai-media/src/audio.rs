//! 音频转录 — Whisper 集成

use super::{AnalysisResult, AnalysisTask, MediaMetadata};

/// 音频转录（通过Whisper模型）
pub async fn transcribe(task: &AnalysisTask) -> AnalysisResult {
    let start = std::time::Instant::now();

    // Stub: Whisper 转录
    // 生产环境: whisper-rs / whisper.cpp 集成
    let transcript = "[Whisper stub] Audio transcription placeholder".to_string();

    AnalysisResult {
        success: true,
        extracted_text: Some(transcript),
        structured_data: None,
        description: None,
        confidence: 0.9,
        processing_time_ms: start.elapsed().as_millis() as u64,
        metadata: Some(MediaMetadata {
            width: None, height: None,
            duration_secs: task.max_duration_secs.into(),
            file_size_bytes: task.content.len() as u64,
            format: Some(task.mime_type.clone()),
            codec: None,
        }),
        error: None,
    }
}
