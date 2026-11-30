//! Purpose: Define gateway registry mutations and explicit persistence boundaries.
//! Invariants: Registry mutation results are published only through the shared durable authority.
//! Outbound module/file tree:
//! crates/jcode-base/src/gateway/registry.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! ├── external: hex [runtime]
//! ├── external: jcode-gateway-types [runtime]
//! ├── external: rand [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: sha2 [runtime]
//! ├── external: std [runtime]
//! └── external: tempfile [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/gateway/registry.rs
//! ├── crates/jcode-base/src/gateway.rs
//! ├── crates/jcode-base/src/gateway/authority.rs
//! ├── crates/jcode-base/src/gateway/control.rs
//! ├── crates/jcode-base/src/gateway/control_tests.rs
//! ├── crates/jcode-base/src/gateway/http.rs
//! └── crates/jcode-base/src/gateway/lifecycle_tests.rs
use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::storage;
use jcode_gateway_types::{PairedDevice, PairingCode};

// ---------------------------------------------------------------------------
// Device registry (persisted to ~/.jcode/devices.json)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DeviceRegistry {
    pub devices: Vec<PairedDevice>,
    #[serde(default)]
    pub pending_codes: Vec<PairingCode>,
}

impl DeviceRegistry {
    /// Load from ~/.jcode/devices.json
    pub fn load() -> Self {
        let path = match storage::jcode_dir() {
            Ok(d) => d.join("devices.json"),
            Err(_) => return Self::default(),
        };
        if !path.exists() {
            return Self::default();
        }
        match std::fs::read_to_string(&path) {
            Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Save to ~/.jcode/devices.json
    pub fn save(&self) -> Result<()> {
        let path = storage::jcode_dir()?.join("devices.json");
        self.persist_at(&path)
    }

    /// Serialize a complete snapshot. Authority holds the transaction lock when
    /// calling this writer, while `save` retains its legacy replacement contract.
    pub(super) fn persist_at(&self, path: &std::path::Path) -> Result<()> {
        use anyhow::Context;
        use std::io::Write;
        let parent = path.parent().context("Registry needs a parent directory")?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(&serde_json::to_vec_pretty(self)?)?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    }

    /// Generate a 6-digit pairing code, valid for 5 minutes
    pub fn generate_pairing_code(&mut self) -> String {
        use rand::Rng;
        let code: String = format!("{:06}", rand::rng().random_range(0..1_000_000u32));
        let now = chrono::Utc::now();
        let expires = now + chrono::Duration::minutes(5);

        // Clean up expired codes
        let now_str = now.to_rfc3339();
        self.pending_codes.retain(|c| c.expires_at > now_str);

        self.pending_codes.push(PairingCode {
            code: code.clone(),
            created_at: now.to_rfc3339(),
            expires_at: expires.to_rfc3339(),
        });

        code
    }

    /// Validate a pairing code and consume it. Returns true if valid.
    pub fn validate_code(&mut self, code: &str) -> bool {
        let now = chrono::Utc::now().to_rfc3339();
        if let Some(idx) = self
            .pending_codes
            .iter()
            .position(|c| c.code == code && c.expires_at > now)
        {
            self.pending_codes.remove(idx);
            true
        } else {
            false
        }
    }

    /// Register a new paired device. Returns the auth token.
    pub fn pair_device(
        &mut self,
        device_id: String,
        device_name: String,
        apns_token: Option<String>,
    ) -> String {
        use rand::Rng;
        // Generate a random auth token
        let token_bytes: [u8; 32] = rand::rng().random();
        let token = hex::encode(token_bytes);

        // Store hash of token, not the token itself
        let mut hasher = Sha256::new();
        hasher.update(token.as_bytes());
        let token_hash = format!("sha256:{}", hex::encode(hasher.finalize()));

        let now = chrono::Utc::now().to_rfc3339();

        // Remove existing device with same ID (re-pairing)
        self.devices.retain(|d| d.id != device_id);

        self.devices.push(PairedDevice {
            id: device_id,
            name: device_name,
            apns_token,
            token_hash,
            paired_at: now.clone(),
            last_seen: now,
        });

        token
    }

    /// Validate an auth token. Returns the device if valid.
    pub fn validate_token(&self, token: &str) -> Option<&PairedDevice> {
        let mut hasher = Sha256::new();
        hasher.update(token.as_bytes());
        let token_hash = format!("sha256:{}", hex::encode(hasher.finalize()));

        self.devices.iter().find(|d| d.token_hash == token_hash)
    }

    /// Update last_seen for a device
    pub fn touch_device(&mut self, token: &str) {
        let mut hasher = Sha256::new();
        hasher.update(token.as_bytes());
        let token_hash = format!("sha256:{}", hex::encode(hasher.finalize()));
        let now = chrono::Utc::now().to_rfc3339();

        if let Some(device) = self.devices.iter_mut().find(|d| d.token_hash == token_hash) {
            device.last_seen = now;
        }
    }
}
