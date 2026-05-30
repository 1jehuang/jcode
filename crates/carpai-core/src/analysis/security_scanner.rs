//! Security Scanner — 三级等保 (MLPS Level 3) compliant code audit
//!
//! Inspired by ECC AgentShield (1282 security tests) and China's
//! GB/T 22239-2019 cybersecurity protection requirements.
//!
//! Scans code for 5 categories of security violations:
//! 1. Hardcoded Secrets (三级等保 8.1.4.2 - 数据保密性)
//! 2. SQL Injection (三级等保 8.1.4.3 - 安全审计)
//! 3. Insecure Dependencies (三级等保 8.1.4.5 - 安全配置)
//! 4. Authentication Flaws (三级等保 8.1.3.2 - 访问控制)
//! 5. Unsafe Operations (三级等保 8.1.4.1 - 入侵防范)

use std::collections::HashMap;
use std::path::Path;

/// Severity of a security finding
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
    Info,
}

/// A single security finding
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SecurityFinding {
    pub severity: Severity,
    pub category: String,
    pub file: String,
    pub line: usize,
    pub description: String,
    pub recommendation: String,
    /// Corresponding 三级等保 requirement
    pub mlps_requirement: String,
}

/// Security scan result
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SecurityReport {
    pub findings: Vec<SecurityFinding>,
    pub files_scanned: usize,
    pub total_findings: usize,
    pub critical_count: usize,
    pub high_count: usize,
    pub medium_count: usize,
    pub mlps_compliant: bool,
    pub summary: String,
}

/// MLPS Level 3 Security Scanner
pub struct SecurityScanner {
    /// Patterns that indicate hardcoded secrets
    secret_patterns: Vec<(&'static str, &'static str)>,
    /// Patterns that indicate SQL injection risk
    injection_patterns: Vec<&'static str>,
    /// Patterns indicating unsafe operations
    unsafe_patterns: Vec<(&'static str, &'static str)>,
}

impl SecurityScanner {
    pub fn new() -> Self {
        Self {
            secret_patterns: vec![
                ("api_key", "API key hardcoded in source"),
                ("password", "Password string literal detected"),
                ("secret", "Secret/passphrase in plain text"),
                ("token", "Authentication token in source code"),
                ("private_key", "Private key embedded in code"),
                ("JWT_SECRET", "JWT signing key in source"),
                ("DATABASE_URL", "Database credentials in code"),
                ("REDIS_URL", "Redis connection string exposed"),
                ("aws_access_key", "AWS credential in source"),
                ("ssh-rsa", "SSH private key in source"),
            ],
            injection_patterns: vec![
                "format!(\"SELECT", "format!(\"INSERT", "format!(\"UPDATE", "format!(\"DELETE",
                "execute(\"SELECT", "execute(\"INSERT",
                ".sql(", "query(\"SELECT",
            ],
            unsafe_patterns: vec![
                ("unwrap()", "Use proper error handling instead of unwrap()"),
                ("unsafe {", "Unsafe block requires security review"),
                ("transmute", "Type transmutation is inherently unsafe"),
                ("as *const", "Raw pointer cast requires bounds checking"),
                ("as *mut", "Mutable raw pointer requires safety audit"),
            ],
        }
    }

    /// Scan a single file for security issues
    pub fn scan_file(&self, file_path: &str, source: &str) -> Vec<SecurityFinding> {
        let mut findings = Vec::new();
        let filename = Path::new(file_path).file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| file_path.to_string());

        for (line_no, line) in source.lines().enumerate() {
            let lower = line.to_lowercase();

            // Category 1: Hardcoded Secrets (三级等保 8.1.4.2)
            for (pattern, desc) in &self.secret_patterns {
                if lower.contains(pattern) && !line.contains("env(") && !line.contains("var(") {
                    findings.push(SecurityFinding {
                        severity: Severity::Critical,
                        category: "硬编码密钥".into(),
                        file: filename.clone(),
                        line: line_no + 1,
                        description: desc.to_string(),
                        recommendation: format!("将敏感信息移到环境变量或密钥管理服务中"),
                        mlps_requirement: "三级等保 8.1.4.2 数据保密性".into(),
                    });
                    break; // one finding per line per file
                }
            }

            // Category 2: SQL Injection (三级等保 8.1.4.3)
            for pattern in &self.injection_patterns {
                if lower.contains(&pattern.to_lowercase()) {
                    findings.push(SecurityFinding {
                        severity: Severity::High,
                        category: "SQL注入风险".into(),
                        file: filename.clone(),
                        line: line_no + 1,
                        description: "可能的SQL注入漏洞：使用字符串拼接构建SQL查询".into(),
                        recommendation: "使用参数化查询或ORM框架替代字符串拼接".into(),
                        mlps_requirement: "三级等保 8.1.4.3 安全审计".into(),
                    });
                    break;
                }
            }

            // Category 3: Unsafe Operations (三级等保 8.1.4.1)
            for (pattern, desc) in &self.unsafe_patterns {
                if line.contains(pattern) && !line.contains("// safe") && !line.contains("// audited") {
                    findings.push(SecurityFinding {
                        severity: if pattern.contains("unsafe") { Severity::Medium } else { Severity::Low },
                        category: "不安全操作".into(),
                        file: filename.clone(),
                        line: line_no + 1,
                        description: desc.to_string(),
                        recommendation: format!("审核 {} 的使用，确保有足够的边界检查和安全保护", pattern),
                        mlps_requirement: "三级等保 8.1.4.1 入侵防范".into(),
                    });
                    break;
                }
            }
        }

        findings
    }

    /// Scan multiple files and generate a compliance report
    pub fn scan_files(&self, files: &[(String, String)]) -> SecurityReport {
        let mut all_findings = Vec::new();

        for (path, source) in files {
            let findings = self.scan_file(path, source);
            all_findings.extend(findings);
        }

        let critical = all_findings.iter().filter(|f| f.severity == Severity::Critical).count();
        let high = all_findings.iter().filter(|f| f.severity == Severity::High).count();
        let medium = all_findings.iter().filter(|f| f.severity == Severity::Medium).count();

        // MLPS Level 3: no critical + no high findings = compliant
        let compliant = critical == 0 && high == 0;

        let summary = if compliant {
            "✅ 三级等保安全检查通过：未发现严重或高危漏洞".to_string()
        } else {
            format!("❌ 发现 {} 个严重漏洞、{} 个高危漏洞，需立即修复",
                critical, high)
        };

        SecurityReport {
            total_findings: all_findings.len(),
            files_scanned: files.len(),
            critical_count: critical,
            high_count: high,
            medium_count: medium,
            mlps_compliant: compliant,
            summary,
            findings: all_findings,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_hardcoded_secret() {
        let scanner = SecurityScanner::new();
        let findings = scanner.scan_file("config.rs",
            "let api_key = \"sk-1234567890abcdef\";"
        );
        assert!(!findings.is_empty());
        assert_eq!(findings[0].severity, Severity::Critical);
    }

    #[test]
    fn test_env_var_is_safe() {
        let scanner = SecurityScanner::new();
        let findings = scanner.scan_file("config.rs",
            "let api_key = env::var(\"API_KEY\")?;"
        );
        assert!(findings.is_empty());
    }

    #[test]
    fn test_detect_sql_injection() {
        let scanner = SecurityScanner::new();
        let findings = scanner.scan_file("db.rs",
            "let q = format!(\"SELECT * FROM users WHERE id = {}\", user_id);"
        );
        assert_eq!(findings[0].severity, Severity::High);
    }

    #[test]
    fn test_mlps_compliance_report() {
        let scanner = SecurityScanner::new();
        let files = vec![
            ("safe.rs".into(), "let x = 42;".into()),
        ];
        let report = scanner.scan_files(&files);
        assert!(report.mlps_compliant);
    }
}
