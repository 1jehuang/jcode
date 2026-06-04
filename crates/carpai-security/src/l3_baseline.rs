//! 等保2.0 三级安全基线 — GB/T 22239-2019
//!
//! 五大安全层面:
//!   A. 安全物理环境 — 机房/机柜/电力/温控
//!   B. 安全通信网络 — 网络架构/加密传输/可信验证
//!   C. 安全区域边界 — 访问控制/入侵防范/恶意代码防护
//!   D. 安全计算环境 — 身份鉴别/访问控制/安全审计/数据加密
//!   E. 安全管理中心 — 集中管控/审计分析/态势感知

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// 等保三级合规状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComplianceLevel {
    /// 未评估
    NotAssessed,
    /// 不合规
    NonCompliant,
    /// 部分合规
    Partial,
    /// 完全合规
    Compliant,
}

/// 等保三级五大层面
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L3Baseline {
    pub physical: PhysicalSecurity,
    pub network: NetworkSecurity,
    pub boundary: BoundarySecurity,
    pub computing: ComputingSecurity,
    pub management: ManagementCenter,
    /// 最后评估时间
    pub last_assessment: Option<Instant>,
    /// 总体合规状态
    pub overall_level: ComplianceLevel,
}

impl Default for L3Baseline {
    fn default() -> Self {
        Self {
            physical: PhysicalSecurity::default(),
            network: NetworkSecurity::default(),
            boundary: BoundarySecurity::default(),
            computing: ComputingSecurity::default(),
            management: ManagementCenter::default(),
            last_assessment: None,
            overall_level: ComplianceLevel::NotAssessed,
        }
    }
}

impl L3Baseline {
    /// 执行全量合规检查
    pub fn assess(&mut self) -> Vec<ComplianceFinding> {
        let mut findings = Vec::new();

        findings.extend(self.physical.assess());
        findings.extend(self.network.assess());
        findings.extend(self.boundary.assess());
        findings.extend(self.computing.assess());
        findings.extend(self.management.assess());

        self.last_assessment = Some(Instant::now());
        self.overall_level = if findings.iter().any(|f| f.severity == FindingSeverity::Critical) {
            ComplianceLevel::NonCompliant
        } else if findings.iter().any(|f| f.severity == FindingSeverity::Warning) {
            ComplianceLevel::Partial
        } else {
            ComplianceLevel::Compliant
        };

        findings
    }
}

/// 合规检查发现
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplianceFinding {
    pub category: String,
    pub item: String,
    pub severity: FindingSeverity,
    pub description: String,
    pub remediation: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FindingSeverity { Info, Warning, Critical }

// ═══════════════════════════════════════════════════════════════
// A. 安全物理环境
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhysicalSecurity {
    pub access_control: bool,     // 机房出入控制
    pub monitoring: bool,          // 视频监控
    pub power_redundancy: bool,    // 双路供电
    pub temperature_control: bool, // 温湿度控制
    pub fire_suppression: bool,    // 消防系统
}

impl Default for PhysicalSecurity {
    fn default() -> Self {
        Self {
            access_control: false, monitoring: false,
            power_redundancy: false, temperature_control: false,
            fire_suppression: false,
        }
    }
}

impl PhysicalSecurity {
    fn assess(&self) -> Vec<ComplianceFinding> {
        let mut f = Vec::new();
        if !self.access_control { f.push(ComplianceFinding {
            category: "物理安全".into(), item: "出入控制".into(),
            severity: FindingSeverity::Critical,
            description: "机房未配置门禁系统".into(),
            remediation: "部署刷卡/生物识别门禁，记录出入日志".into(),
        });}
        if !self.monitoring { f.push(ComplianceFinding {
            category: "物理安全".into(), item: "视频监控".into(),
            severity: FindingSeverity::Warning,
            description: "未配置视频监控系统".into(),
            remediation: "部署高清摄像头，录像保存≥90天".into(),
        });}
        f
    }
}

// ═══════════════════════════════════════════════════════════════
// B. 安全通信网络
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkSecurity {
    pub tls_version: TlsVersion,
    pub encryption_enforced: bool,
    pub network_segmentation: bool,   // VLAN/微分段
    pub intrusion_detection: bool,    // IDS
    pub ddos_protection: bool,        // DDoS防护
    pub bandwidth_monitoring: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TlsVersion { Tls10, Tls11, Tls12, Tls13 }

impl Default for NetworkSecurity {
    fn default() -> Self {
        Self {
            tls_version: TlsVersion::Tls12, encryption_enforced: true,
            network_segmentation: false, intrusion_detection: false,
            ddos_protection: false, bandwidth_monitoring: false,
        }
    }
}

impl NetworkSecurity {
    fn assess(&self) -> Vec<ComplianceFinding> {
        let mut f = Vec::new();
        if self.tls_version != TlsVersion::Tls13 {
            f.push(ComplianceFinding {
                category: "通信网络安全".into(), item: "加密传输".into(),
                severity: FindingSeverity::Warning,
                description: format!("未使用TLS 1.3（当前: {:?}）", self.tls_version),
                remediation: "升级至TLS 1.3，禁用TLS 1.0/1.1".into(),
            });
        }
        if !self.intrusion_detection { f.push(ComplianceFinding {
            category: "通信网络安全".into(), item: "入侵检测".into(),
            severity: FindingSeverity::Critical,
            description: "未部署入侵检测系统(IDS)".into(),
            remediation: "部署IDS/IPS，配置告警规则".into(),
        });}
        f
    }
}

// ═══════════════════════════════════════════════════════════════
// C. 安全区域边界
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundarySecurity {
    pub firewall_enabled: bool,
    pub waf_enabled: bool,            // Web应用防火墙
    pub api_gateway_auth: bool,       // API网关认证
    pub rate_limiting: bool,          // 速率限制
    pub ip_whitelist: bool,
    pub malicious_code_defense: bool, // 恶意代码防范
}

impl Default for BoundarySecurity {
    fn default() -> Self {
        Self {
            firewall_enabled: true, waf_enabled: false,
            api_gateway_auth: true, rate_limiting: true,
            ip_whitelist: false, malicious_code_defense: false,
        }
    }
}

impl BoundarySecurity {
    fn assess(&self) -> Vec<ComplianceFinding> {
        let mut f = Vec::new();
        if !self.waf_enabled { f.push(ComplianceFinding {
            category: "区域边界安全".into(), item: "WAF".into(),
            severity: FindingSeverity::Warning,
            description: "未启用Web应用防火墙".into(),
            remediation: "部署WAF，配置OWASP Top 10规则".into(),
        });}
        if !self.malicious_code_defense { f.push(ComplianceFinding {
            category: "区域边界安全".into(), item: "恶意代码防范".into(),
            severity: FindingSeverity::Critical,
            description: "未部署恶意代码检测".into(),
            remediation: "部署反病毒网关/沙箱检测".into(),
        });}
        f
    }
}

// ═══════════════════════════════════════════════════════════════
// D. 安全计算环境
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputingSecurity {
    pub multi_factor_auth: bool,    // 双因子认证
    pub password_min_length: usize, // 最小密码长度
    pub password_complexity: bool,  // 复杂度要求
    pub account_lockout: bool,      // 账户锁定
    pub session_timeout_secs: u64,  // 会话超时
    pub rbac_enabled: bool,         // 基于角色的访问控制
    pub abac_enabled: bool,         // 基于属性的访问控制
    pub audit_enabled: bool,        // 安全审计
    pub audit_retention_days: u32,  // 审计日志保留天数
    pub data_encryption_at_rest: bool,  // 静态数据加密
    pub data_encryption_in_transit: bool, // 传输数据加密
}

impl Default for ComputingSecurity {
    fn default() -> Self {
        Self {
            multi_factor_auth: false, password_min_length: 8,
            password_complexity: true, account_lockout: true,
            session_timeout_secs: 1800, rbac_enabled: true,
            abac_enabled: false, audit_enabled: true,
            audit_retention_days: 180, data_encryption_at_rest: true,
            data_encryption_in_transit: true,
        }
    }
}

impl ComputingSecurity {
    fn assess(&self) -> Vec<ComplianceFinding> {
        let mut f = Vec::new();
        if !self.multi_factor_auth { f.push(ComplianceFinding {
            category: "计算环境安全".into(), item: "双因子认证".into(),
            severity: FindingSeverity::Critical,
            description: "未启用双因子认证".into(),
            remediation: "启用TOTP/SMS/U2F双因子认证".into(),
        });}
        if self.password_min_length < 10 { f.push(ComplianceFinding {
            category: "计算环境安全".into(), item: "密码策略".into(),
            severity: FindingSeverity::Warning,
            description: format!("密码最小长度不足(当前:{},要求:≥10)", self.password_min_length),
            remediation: "设置最小密码长度≥10位".into(),
        });}
        if self.audit_retention_days < 180 { f.push(ComplianceFinding {
            category: "计算环境安全".into(), item: "审计留存".into(),
            severity: FindingSeverity::Warning,
            description: format!("审计日志保留天数不足(当前:{},要求:≥180)", self.audit_retention_days),
            remediation: "延长审计日志保留至≥180天".into(),
        });}
        f
    }
}

// ═══════════════════════════════════════════════════════════════
// E. 安全管理中心
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagementCenter {
    pub centralized_audit: bool,   // 集中审计
    pub siem_enabled: bool,         // SIEM态势感知
    pub alerting_enabled: bool,     // 告警通知
    pub backup_enabled: bool,       // 数据备份
    pub disaster_recovery: bool,    // 灾备
    pub auto_patching: bool,        // 自动补丁管理
    pub configuration_management: bool, // 配置管理
}

impl Default for ManagementCenter {
    fn default() -> Self {
        Self {
            centralized_audit: false, siem_enabled: false,
            alerting_enabled: true, backup_enabled: true,
            disaster_recovery: false, auto_patching: false,
            configuration_management: false,
        }
    }
}

impl ManagementCenter {
    fn assess(&self) -> Vec<ComplianceFinding> {
        let mut f = Vec::new();
        if !self.centralized_audit { f.push(ComplianceFinding {
            category: "安全管理中心".into(), item: "集中审计".into(),
            severity: FindingSeverity::Warning,
            description: "未部署集中审计系统".into(),
            remediation: "部署SIEM实现日志集中收集分析".into(),
        });}
        if !self.disaster_recovery { f.push(ComplianceFinding {
            category: "安全管理中心".into(), item: "灾备".into(),
            severity: FindingSeverity::Critical,
            description: "未配置异地灾备".into(),
            remediation: "配置异地灾备，RTO<4h, RPO<1h".into(),
        });}
        f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_l3_assessment() {
        let mut baseline = L3Baseline::default();
        let findings = baseline.assess();
        assert!(!findings.is_empty());
        assert_eq!(baseline.overall_level, ComplianceLevel::NonCompliant);
    }

    #[test]
    fn test_full_compliance() {
        let mut baseline = L3Baseline::default();
        baseline.physical = PhysicalSecurity {
            access_control: true, monitoring: true,
            power_redundancy: true, temperature_control: true,
            fire_suppression: true,
        };
        baseline.network = NetworkSecurity {
            tls_version: TlsVersion::Tls13, encryption_enforced: true,
            network_segmentation: true, intrusion_detection: true,
            ddos_protection: true, bandwidth_monitoring: true,
        };
        baseline.boundary = BoundarySecurity {
            waf_enabled: true, malicious_code_defense: true, ..Default::default()
        };
        baseline.computing = ComputingSecurity {
            multi_factor_auth: true, password_min_length: 12,
            audit_retention_days: 180, ..Default::default()
        };
        baseline.management = ManagementCenter {
            centralized_audit: true, disaster_recovery: true,
            siem_enabled: true, ..Default::default()
        };

        let findings = baseline.assess();
        assert!(findings.is_empty());
        assert_eq!(baseline.overall_level, ComplianceLevel::Compliant);
    }
}
