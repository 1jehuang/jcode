//! TelemetryTracer — OpenTelemetry Span 层次结构
//! 移植自 Claude Code: src/utils/telemetry/sessionTracing.ts (928行)
use std::time::Instant;
use serde::{Deserialize, Serialize};

/// Span 类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpanKind {
    Interaction,
    LlmRequest,
    ToolExecution,
    Compaction,
    CacheOperation,
    Internal,
}

/// Span 上下文 (trace_id + parent_span_id)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpanContext {
    pub trace_id: String,
    pub parent_span_id: Option<String>,
    pub span_id: String,
}

/// 单个 Span
#[derive(Debug, Clone)]
pub struct Span {
    pub name: String,
    pub kind: SpanKind,
    pub context: SpanContext,
    pub started_at: Instant,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Span>,
}

impl Span {
    pub fn root(name: &str) -> Self {
        Self {
            name: name.to_string(),
            kind: SpanKind::Interaction,
            context: SpanContext {
                trace_id: uuid(),
                parent_span_id: None,
                span_id: uuid(),
            },
            started_at: Instant::now(),
            attributes: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn child(&self, name: &str) -> Self {
        Self {
            name: name.to_string(),
            kind: SpanKind::Internal,
            context: SpanContext {
                trace_id: self.context.trace_id.clone(),
                parent_span_id: Some(self.context.span_id.clone()),
                span_id: uuid(),
            },
            started_at: Instant::now(),
            attributes: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn with_attr(mut self, key: &str, value: &str) -> Self {
        self.attributes.push((key.to_string(), value.to_string()));
        self
    }

    pub fn with_tokens(mut self, input: u64, output: u64, cache: Option<u64>) -> Self {
        self.attributes.push(("input_tokens".into(), input.to_string()));
        self.attributes.push(("output_tokens".into(), output.to_string()));
        if let Some(c) = cache {
            self.attributes.push(("cache_tokens".into(), c.to_string()));
        }
        self
    }

    pub fn with_kind(mut self, kind: SpanKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn depth(&self) -> usize {
        1 + self.children.iter().map(|c| c.depth()).max().unwrap_or(0)
    }

    /// 结束 Span，返回耗时 (ms)
    pub fn end(self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    /// 结束并记录到 tracing
    pub fn end_and_log(self) -> u64 {
        let elapsed = self.end();
        tracing::info!(
            span = self.name,
            kind = ?self.kind,
            elapsed_ms = elapsed,
            trace_id = self.context.trace_id,
            "Span completed"
        );
        elapsed
    }
}

/// 全局 TelemetryTracer
pub struct TelemetryTracer {
    pub root_span: Option<Span>,
}

impl TelemetryTracer {
    pub fn new() -> Self {
        Self { root_span: None }
    }

    pub fn start_interaction(&mut self, name: &str) -> &Span {
        let span = Span::root(name);
        self.root_span = Some(span);
        self.root_span.as_ref().unwrap()
    }

    pub fn end_interaction(&mut self) -> Option<u64> {
        self.root_span.take().map(|s| s.end_and_log())
    }
}

impl Default for TelemetryTracer {
    fn default() -> Self {
        Self::new()
    }
}

fn uuid() -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    Instant::now().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_span_hierarchy() {
        let root = Span::root("Interaction");
        let llm = root.child("LLM Request").with_kind(SpanKind::LlmRequest);
        let tool = llm.child("Tool Execution").with_kind(SpanKind::ToolExecution);
        assert_eq!(root.depth(), 1);
        assert_eq!(llm.depth(), 1);
        assert_eq!(tool.depth(), 1);
    }

    #[test]
    fn test_span_with_tokens() {
        let span = Span::root("Test")
            .with_tokens(1000, 500, Some(200));
        assert_eq!(span.attributes.len(), 3);
    }

    #[test]
    fn test_span_end_returns_elapsed() {
        let span = Span::root("Test");
        let elapsed = span.end();
        assert!(elapsed < 1); // 应该很快
    }
}
