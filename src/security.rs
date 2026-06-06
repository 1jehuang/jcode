//! 安全模块（轻量兼容桩 — CLI 模式）
//!
//! 完整的等保2.0三级安全实现位于 `crates/carpai-security/`:
//!   - l3_baseline: GB/T 22239-2019 五大安全层面 (物理/网络/边界/计算/管理)
//!   - waf:         Web应用防火墙
//!   - ddos:        DDoS防护 (令牌桶+滑动窗口+IP黑名单)
//!   - ids:         入侵检测系统
//!   - siem:        安全信息与事件管理
//!   - audit_chain: SHA-256 区块链式审计链
//!   - encryption:  AES-256-GCM 静态加密 + TLS 1.3
//!
//! CLI 模式默认不加载完整安全栈（个人开发者无需等保合规）。
//! Enterprise 模式通过 `server-enterprise` feature 启用 carpai-security。
//!
//! 合规文档: compliance/MLPS_LEVEL3_FRAMEWORK.md (等保三级完整框架)
//!          compliance/SOC2_TYPE_I_FRAMEWORK.md  (SOC2 Type I 框架)

/// CLI 模式下的安全桩（企业版使用 carpai-security::l3_baseline）
pub fn placeholder() -> &'static str { "security (enterprise mode loads carpai-security)" }

