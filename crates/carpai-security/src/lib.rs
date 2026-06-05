//! CarpAI Security — 等保2.0三级 + WAF + DDoS防护
//!
//! 对标:
//!   - GB/T 22239-2019 信息安全技术 网络安全等级保护基本要求
//!   - 等保2.0 三级: 安全物理环境/通信网络/区域边界/计算环境/管理中心
//!
//! 模块:
//!   - l3_baseline: 等保三级基线实现
//!   - waf: Web应用防火墙
//!   - ddos: DDoS防护 (令牌桶+滑动窗口+IP黑名单)
//!   - audit_chain: 区块链式审计链 (SHA-256链式密封)
//!   - encryption: AES-256-GCM 静态加密 + TLS 1.3 传输加密

pub mod l3_baseline;
pub mod waf;
pub mod ddos;
pub mod ids;
pub mod siem;
pub mod audit_chain;
pub mod encryption;
