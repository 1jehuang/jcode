use anyhow::Result;
use sha2::{Digest, Sha256};

use crate::storage;
use jcode_gateway_types::{PairedDevice, PairingCode};

// ---------------------------------------------------------------------------
// Device registry (persisted to ~/.jcode/devices.json)
// ---------------------------------------------------------------------------

/// Failed guesses while a pairing code is pending that revoke all pending
/// codes. Keeps the 6-digit code space from being enumerated over the gateway
/// port.
const MAX_FAILED_PAIRING_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DeviceRegistry {
    pub devices: Vec<PairedDevice>,
    #[serde(default)]
    pub pending_codes: Vec<PairingCode>,
    /// Consecutive failed pairing-code guesses since the last issued code or
    /// successful pair. Persisted because each gateway request reloads the
    /// registry from disk.
    #[serde(default)]
    pub failed_pairing_attempts: u32,
    /// In-memory state could not be written to disk yet. The gateway must not
    /// reload over it or accept a pairing until persistence succeeds.
    #[serde(skip)]
    pub(crate) unsaved_changes: bool,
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

    /// Atomically save to ~/.jcode/devices.json
    pub fn save(&mut self) -> Result<()> {
        self.unsaved_changes = true;
        let path = storage::jcode_dir()?.join("devices.json");
        storage::write_json(&path, self)?;
        self.unsaved_changes = false;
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
        self.failed_pairing_attempts = 0;

        let _ = self.save();
        code
    }

    /// Validate a pairing code and consume it. Returns true if valid.
    ///
    /// Failed guesses while a code is pending are counted; after
    /// [`MAX_FAILED_PAIRING_ATTEMPTS`] failures all pending codes are revoked
    /// so an attacker cannot enumerate the 6-digit code space.
    pub fn validate_code(&mut self, code: &str) -> bool {
        let now = chrono::Utc::now().to_rfc3339();
        self.pending_codes.retain(|c| c.expires_at > now);
        if self.pending_codes.is_empty() {
            if self.failed_pairing_attempts != 0 {
                self.failed_pairing_attempts = 0;
                let _ = self.save();
            }
            return false;
        }

        if let Some(idx) = self.pending_codes.iter().position(|c| c.code == code) {
            self.pending_codes.remove(idx);
            self.failed_pairing_attempts = 0;
            self.save().is_ok()
        } else {
            self.failed_pairing_attempts = self.failed_pairing_attempts.saturating_add(1);
            if self.failed_pairing_attempts >= MAX_FAILED_PAIRING_ATTEMPTS {
                self.pending_codes.clear();
                self.failed_pairing_attempts = 0;
            }
            let _ = self.save();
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
        self.failed_pairing_attempts = 0;

        let _ = self.save();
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
            let _ = self.save();
        }
    }
}
