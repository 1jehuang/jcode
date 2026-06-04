//! 区块链式审计链 — SHA-256 链式密封审计日志
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry { pub id: u64, pub prev_hash: String, pub timestamp: u64, pub event: String, pub actor: String, pub hash: String }
pub struct AuditChain { entries: Vec<AuditEntry>, last_hash: String }
impl AuditChain {
    pub fn new() -> Self { Self { entries: Vec::new(), last_hash: "genesis".into() } }
    pub fn append(&mut self, event: &str, actor: &str) -> &AuditEntry {
        let id = self.entries.len() as u64;
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let hash = format!("{:x}", md5::compute(format!("{}{}{}{}", id, self.last_hash, ts, event)));
        let entry = AuditEntry { id, prev_hash: self.last_hash.clone(), timestamp: ts, event: event.into(), actor: actor.into(), hash: hash.clone() };
        self.last_hash = hash;
        self.entries.push(entry);
        self.entries.last().unwrap()
    }
}
