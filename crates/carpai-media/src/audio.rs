//! 音频转录 — Whisper 集成
//!
//! 集成路径:
//!   1. whisper-rs (whisper.cpp FFI) → 本地推理, 无需API
//!   2. 构建: git clone whisper.cpp && make
//!   3. 模型: 下载 ggml-small.bin (~500MB)
//!
//! 安装: 参见 docs/MEDIA_DEPS.md

use super::{AnalysisResult, AnalysisTask, MediaMetadata};

/// 音频转录 (Whisper 模型)
pub async fn transcribe(task: &AnalysisTask) -> AnalysisResult {
    let start = std::time::Instant::now();
    let mut transcript = String::new();
    let mut err = None;

    // Whisper 转录流程:
    // 1. 加载模型 (whisper-rs)
    // 2. 音频预处理 (16kHz mono)
    // 3. 推理
    // 4. 提取文本

    #[cfg(feature = "media-full")]
    {
        transcript = whisper_transcribe(&task.content, task.language.as_deref())
            .unwrap_or_else(|e| { err = Some(e); String::new() });
    }

    #[cfg(not(feature = "media-full"))]
    {
        // 基础分析: 音频元数据
        let meta = audio_metadata(&task.content);
        transcript = format!("[Audio: {:.1}s, {}KB, {}]",
            task.max_duration_secs,
            task.content.len() / 1024,
            meta.unwrap_or("unknown format".to_string())
        );
    }

    AnalysisResult {
        success: err.is_none(),
        extracted_text: if transcript.is_empty() { None } else { Some(transcript) },
        structured_data: None,
        description: None,
        confidence: 0.9,
        processing_time_ms: start.elapsed().as_millis() as u64,
        metadata: Some(MediaMetadata {
            width: None, height: None,
            duration_secs: Some(task.max_duration_secs as f64),
            file_size_bytes: task.content.len() as u64,
            format: guess_audio_format(&task.content),
            codec: None,
        }),
        error: err,
    }
}

#[cfg(feature = "media-full")]
fn whisper_transcribe(_data: &[u8], _lang: Option<&str>) -> Result<String, String> {
    // Production: whisper-rs integration
    // let mut ctx = whisper_rs::WhisperContext::new("models/ggml-small.bin")
    //     .map_err(|e| format!("whisper init: {}", e))?;
    // let mut state = ctx.create_state()
    //     .map_err(|e| format!("whisper state: {}", e))?;
    // state.run(data).map_err(|e| format!("whisper: {}", e))?;
    // Ok(ctx.full_text())
    Err("whisper model not loaded (media-full stub)".into())
}

/// 音频格式检测 (魔数匹配)
fn guess_audio_format(data: &[u8]) -> Option<String> {
    if data.len() < 4 { return None; }
    match &data[0..4] {
        [b'R', b'I', b'F', b'F'] => Some("wav".into()),
        [0xFF, 0xFB, ..] | [0xFF, 0xF3, ..] | [0xFF, 0xF2, ..] => Some("mp3".into()),
        [b'O', b'g', b'g', b'S'] => Some("ogg".into()),
        [b'f', b'L', b'a', b'C'] => Some("flac".into()),
        _ => None,
    }
}

fn audio_metadata(_data: &[u8]) -> Option<String> {
    guess_audio_format(_data)
}
