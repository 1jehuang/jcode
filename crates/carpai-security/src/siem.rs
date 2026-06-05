//! SIEM 集成 — 审计事件导出为 Syslog/CEF/JSON 格式
//!
//! 支持格式: Syslog (RFC 5424), CEF (Common Event Format), JSON
//! 导出目标: stdout, file, UDP syslog, TCP syslog

use serde::Serialize;
use std::io::Write;

/// SIEM 事件格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiemFormat {
    Syslog,
    Cef,
    Json,
}

/// SIEM 事件
#[derive(Debug, Clone, Serialize)]
pub struct SiemEvent {
    pub timestamp: u64,
    pub host: String,
    pub app: String,
    pub severity: u8,        // 0-7 (RFC 5424)
    pub facility: u8,        // 0-23
    pub message_id: String,
    pub event_type: String,
    pub source_ip: String,
    pub actor: String,
    pub action: String,
    pub outcome: String,
    pub detail: String,
}

impl SiemEvent {
    pub fn new(event_type: &str, actor: &str, action: &str, outcome: &str) -> Self {
        Self {
            timestamp: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            host: hostname::get().map(|h| h.to_string_lossy().to_string()).unwrap_or_else(|_| "unknown".into()),
            app: "carpai".into(),
            severity: 5, // Notice
            facility: 10, // Security/Authorization
            message_id: format!("CARPAI-{}", event_type.to_uppercase()),
            event_type: event_type.into(),
            source_ip: "0.0.0.0".into(),
            actor: actor.into(),
            action: action.into(),
            outcome: outcome.into(),
            detail: String::new(),
        }
    }

    pub fn with_detail(mut self, detail: &str) -> Self { self.detail = detail.into(); self }
    pub fn with_ip(mut self, ip: &str) -> Self { self.source_ip = ip.into(); self }
    pub fn with_severity(mut self, s: u8) -> Self { self.severity = s; self }
}

/// SIEM 输出器
pub struct SiemExporter {
    format: SiemFormat,
    writer: Box<dyn Write + Send>,
}

impl SiemExporter {
    /// 创建文件导出器
    pub fn to_file(path: &str, format: SiemFormat) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self { format, writer: Box::new(file) })
    }

    /// 创建 stdout 导出器
    pub fn to_stdout(format: SiemFormat) -> Self {
        Self { format, writer: Box::new(std::io::stdout()) }
    }

    /// 导出单个事件
    pub fn export(&mut self, event: &SiemEvent) -> std::io::Result<()> {
        match self.format {
            SiemFormat::Syslog => {
                writeln!(self.writer,
                    "<{}>1 {} {} {} {} {} - {}",
                    event.facility * 8 + event.severity,
                    iso8601(event.timestamp),
                    event.host,
                    event.app,
                    event.message_id,
                    event.event_type,
                    event.detail
                )?;
            }
            SiemFormat::Cef => {
                writeln!(self.writer,
                    "CEF:0|carpai|carpai-server|1.0|{}|{}|{}|src={} suser={} act={} outcome={} msg={}",
                    event.event_type,
                    event.action,
                    event.severity,
                    event.source_ip,
                    event.actor,
                    event.action,
                    event.outcome,
                    event.detail
                )?;
            }
            SiemFormat::Json => {
                let json = serde_json::to_string(event)?;
                writeln!(self.writer, "{}", json)?;
            }
        }
        Ok(())
    }

    /// 批量导出
    pub fn export_batch(&mut self, events: &[SiemEvent]) -> std::io::Result<()> {
        for e in events { self.export(e)?; }
        Ok(())
    }
}

fn iso8601(ts: u64) -> String {
    // Simplified ISO8601
    use chrono::TimeZone;
    chrono::Utc.timestamp_opt(ts as i64, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| ts.to_string())
}
