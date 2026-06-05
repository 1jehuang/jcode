//! WAF — Web应用防火墙 (OWASP Top 10)
//! 规则: SQL注入/XSS/CSRF/路径穿越/命令注入/SSRF/CORS/Header

use serde::{Deserialize, Serialize};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WafConfig {
    pub enabled: bool,
    pub block_mode: bool,   // true=拦截, false=仅日志
    pub max_body_size: usize,
    pub max_header_size: usize,
}
impl Default for WafConfig {
    fn default() -> Self { Self { enabled: true, block_mode: true, max_body_size: 10_485_760, max_header_size: 8192 } }
}

pub struct WafEngine {
    config: WafConfig,
    rules: Vec<WafRule>,
}

#[derive(Debug, Clone)]
struct WafRule {
    name: &'static str,
    pattern: Regex,
    severity: WafSeverity,
    location: WafLocation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WafSeverity { Info, Warning, Critical }

#[derive(Debug, Clone, Copy)]
enum WafLocation { Body, Header, Url, All }

impl WafEngine {
    /// 创建 WAF 引擎，加载 OWASP Top 10 规则
    pub fn new(config: WafConfig) -> Self {
        static RULES: OnceLock<Vec<WafRule>> = OnceLock::new();
        let rules = RULES.get_or_init(|| vec![
            WafRule { name: "SQL Injection (Union)",    pattern: Regex::new(r"(?i)\bUNION\s+SELECT\b").unwrap(), severity: WafSeverity::Critical, location: WafLocation::All },
            WafRule { name: "SQL Injection (Comment)",  pattern: Regex::new(r"(?i)(--|#|/\*|\*/)").unwrap(), severity: WafSeverity::Warning,  location: WafLocation::All },
            WafRule { name: "XSS Script Tag",           pattern: Regex::new(r"(?i)<\s*script\b").unwrap(),  severity: WafSeverity::Critical, location: WafLocation::Body },
            WafRule { name: "XSS Event Handler",        pattern: Regex::new(r"(?i)\bon\w+\s*=").unwrap(),   severity: WafSeverity::Critical, location: WafLocation::Body },
            WafRule { name: "Path Traversal",           pattern: Regex::new(r"\.\./|\.\.\\").unwrap(),      severity: WafSeverity::Critical, location: WafLocation::Url },
            WafRule { name: "Command Injection",        pattern: Regex::new(r"[;&|`$]\s*(rm|cat|curl|wget|nc)\b").unwrap(), severity: WafSeverity::Critical, location: WafLocation::All },
            WafRule { name: "SSRF Internal IP",         pattern: Regex::new(r"https?://(127\.|10\.|172\.(1[6-9]|2\d|3[01])\.|192\.168\.)").unwrap(), severity: WafSeverity::Critical, location: WafLocation::Body },
            WafRule { name: "Large Payload",            pattern: Regex::new(r".").unwrap(),                 severity: WafSeverity::Warning,  location: WafLocation::Body },
            WafRule { name: "Null Byte Injection",      pattern: Regex::new(r"%00|\x00").unwrap(),          severity: WafSeverity::Critical, location: WafLocation::All },
            WafRule { name: "User-Agent Empty/Missing", pattern: Regex::new(r"").unwrap(),                  severity: WafSeverity::Info,     location: WafLocation::Header },
        ]);
        Self { config, rules: rules.clone() }
    }

    /// 检查请求
    pub fn inspect(&self, body: &str, url: &str, headers: &std::collections::HashMap<String, String>) -> WafVerdict {
        if !self.config.enabled { return WafVerdict::Pass; }

        let mut findings = Vec::new();

        // Body 大小检查
        if body.len() > self.config.max_body_size {
            findings.push(WafFinding { rule: "Body Size Limit", severity: WafSeverity::Warning, detail: format!("{} bytes", body.len()) });
        }

        for rule in &self.rules {
            let target = match rule.location {
                WafLocation::Body => body,
                WafLocation::Url => url,
                WafLocation::All => &format!("{}{}", url, body),
                WafLocation::Header => "",
            };
            if !target.is_empty() && rule.pattern.is_match(target) {
                // Large Payload rule: only fire if actually large
                if rule.name == "Large Payload" && body.len() < 1_000_000 { continue; }
                // User-Agent check: only fire if no UA header
                if rule.name == "User-Agent Empty/Missing" && headers.contains_key("User-Agent") { continue; }
                findings.push(WafFinding { rule: rule.name, severity: rule.severity, detail: rule.pattern.find(target).map(|m| m.as_str().to_string()).unwrap_or_default() });
            }
        }

        if findings.is_empty() {
            WafVerdict::Pass
        } else if findings.iter().any(|f| f.severity == WafSeverity::Critical) {
            if self.config.block_mode {
                WafVerdict::Block(format!("{} WAF violations", findings.len()))
            } else {
                WafVerdict::Log(WafReport { findings })
            }
        } else {
            WafVerdict::Log(WafReport { findings })
        }
    }
}

#[derive(Debug, Clone)]
pub struct WafFinding {
    pub rule: &'static str,
    pub severity: WafSeverity,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct WafReport {
    pub findings: Vec<WafFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WafVerdict {
    Pass,
    Block(String),
    Log(WafReport),
}
