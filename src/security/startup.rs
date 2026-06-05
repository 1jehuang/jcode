//! 等保2.0三级启动检查 — 服务启动前安全基线验证
//!
//! 在 server startup 中调用:
//!   security::startup::run_l3_assessment() → Vec<ComplianceFinding>
//!   if critical: 阻止启动并输出整改清单

use carpai_security::l3_baseline::{L3Baseline, ComplianceLevel, ComplianceFinding, FindingSeverity};
use tracing::{info, warn};

/// 在服务启动时运行等保三级评估
/// 返回: 合规发现清单
/// 如果存在 Critical 级别问题，应该阻止生产环境启动
pub fn run_l3_assessment() -> Vec<ComplianceFinding> {
    let mut baseline = L3Baseline::default();
    let findings = baseline.assess();

    let critical: Vec<_> = findings.iter().filter(|f| f.severity == FindingSeverity::Critical).collect();
    let warnings: Vec<_> = findings.iter().filter(|f| f.severity == FindingSeverity::Warning).collect();

    info!(
        "[Security/L3] 等保2.0三级评估完成: {} Critical, {} Warning, overall={:?}",
        critical.len(), warnings.len(), baseline.overall_level
    );

    for f in &critical {
        warn!("[Security/L3] CRITICAL: [{}] {} — {}", f.category, f.item, f.remediation);
    }

    if baseline.overall_level == ComplianceLevel::Compliant {
        info!("[Security/L3] 等保2.0三级全项合规，可以安全启动");
    } else {
        warn!("[Security/L3] 存在不合规项，请在生产环境解决后重新评估");
    }

    findings
}
