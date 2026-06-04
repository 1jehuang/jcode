//! 多模态分析流水线编排
use super::{AnalysisResult, AnalysisTask, MediaType};
use futures::future;
pub async fn orchestrate(tasks: &[AnalysisTask]) -> Vec<AnalysisResult> {
    let futures: Vec<_> = tasks.iter().map(|t| async {
        match t.media_type {
            MediaType::Image => super::image::analyze(t).await,
            MediaType::Audio => super::audio::transcribe(t).await,
            MediaType::Video => super::video::analyze(t).await,
            MediaType::Chart => super::chart::parse(t).await,
            MediaType::WebPage => super::webpage::analyze(t).await,
            _ => AnalysisResult {
                success: false, extracted_text: None, structured_data: None,
                description: None, confidence: 0.0, processing_time_ms: 0,
                metadata: None,
                error: Some(format!("unsupported type: {:?}", t.media_type)),
            }
        }
    }).collect();
    future::join_all(futures).await
}
