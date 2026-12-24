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

#[derive(Debug, Clone, Default)]
pub(crate) struct UnsavedPairingLockout {
    revoked_codes: Vec<PairingCode>,
    attempted_codes: Vec<PairingCode>,
    failed_attempts: u32,
}

fn same_pairing_code(a: &PairingCode, b: &PairingCode) -> bool {
    a.code == b.code && a.created_at == b.created_at && a.expires_at == b.expires_at
}

fn same_pending_codes(a: &[PairingCode], b: &[PairingCode]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut a = a.to_vec();
    let mut b = b.to_vec();
    let sort = |codes: &mut Vec<PairingCode>| {
        codes.sort_by(|a, b| {
            a.code
                .cmp(&b.code)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.expires_at.cmp(&b.expires_at))
        });
    };
    sort(&mut a);
    sort(&mut b);
    a.iter().zip(&b).all(|(a, b)| same_pairing_code(a, b))
}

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
    /// Lockout state that failed to persist. It is reconciled onto a fresh
    /// disk load so newer device changes or pairing codes are not overwritten.
    #[serde(skip)]
    pub(crate) unsaved_pairing_lockout: Option<UnsavedPairingLockout>,
}

impl DeviceRegistry {
    pub(crate) fn try_load() -> Result<Option<Self>> {
        let path = storage::jcode_dir()?.join("devices.json");
        if !path.exists() {
            return Ok(None);
        }
        let contents = std::fs::read_to_string(&path)?;
        Ok(Some(serde_json::from_str(&contents)?))
    }

    /// Load from ~/.jcode/devices.json
    pub fn load() -> Self {
        Self::try_load().ok().flatten().unwrap_or_default()
    }

    /// Atomically save to ~/.jcode/devices.json
    pub fn save(&mut self) -> Result<()> {
        self.unsaved_changes = true;
        let path = storage::jcode_dir()?.join("devices.json");
        storage::write_json(&path, self)?;
        self.unsaved_changes = false;
        self.unsaved_pairing_lockout = None;
        Ok(())
    }

    fn pending_code_snapshot(&self) -> Vec<PairingCode> {
        let mut codes = self.pending_codes.clone();
        codes.sort_by(|a, b| {
            a.code
                .cmp(&b.code)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.expires_at.cmp(&b.expires_at))
        });
        codes
    }

    fn record_unsaved_revocation(&mut self, codes: Vec<PairingCode>) {
        let lockout = self
            .unsaved_pairing_lockout
            .get_or_insert_with(UnsavedPairingLockout::default);
        for code in codes {
            if !lockout
                .revoked_codes
                .iter()
                .any(|revoked| same_pairing_code(revoked, &code))
            {
                lockout.revoked_codes.push(code);
            }
        }
        lockout.attempted_codes.clear();
        lockout.failed_attempts = 0;
    }

    fn record_unsaved_attempts(&mut self, attempted_codes: Vec<PairingCode>, failed_attempts: u32) {
        let lockout = self
            .unsaved_pairing_lockout
            .get_or_insert_with(UnsavedPairingLockout::default);
        lockout.attempted_codes = attempted_codes;
        lockout.failed_attempts = failed_attempts;
    }

    pub(crate) fn apply_unsaved_pairing_lockout(&mut self, lockout: &UnsavedPairingLockout) {
        if !lockout.revoked_codes.is_empty() {
            self.pending_codes.retain(|code| {
                !lockout
                    .revoked_codes
                    .iter()
                    .any(|revoked| same_pairing_code(code, revoked))
            });
        }
        if lockout.failed_attempts > 0
            && same_pending_codes(&self.pending_code_snapshot(), &lockout.attempted_codes)
        {
            self.failed_pairing_attempts =
                self.failed_pairing_attempts.max(lockout.failed_attempts);
        }
        if self.pending_codes.is_empty() {
            self.failed_pairing_attempts = 0;
        }
    }

    pub(crate) fn reload_preserving_unsaved_lockout(&mut self) {
        let lockout = self.unsaved_pairing_lockout.take();
        match Self::try_load() {
            Ok(loaded) => {
                let mut latest = loaded.unwrap_or_default();
                if let Some(lockout) = lockout {
                    latest.apply_unsaved_pairing_lockout(&lockout);
                    latest.unsaved_pairing_lockout = Some(lockout);
                }
                latest.unsaved_changes = true;
                *self = latest;
            }
            Err(_) => {
                self.unsaved_changes = true;
                self.unsaved_pairing_lockout = lockout;
            }
        }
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
            let consumed = self.pending_codes.remove(idx);
            self.failed_pairing_attempts = 0;
            if self.save().is_err() {
                self.record_unsaved_revocation(vec![consumed]);
                false
            } else {
                true
            }
        } else {
            let attempted_codes = self.pending_code_snapshot();
            self.failed_pairing_attempts = self.failed_pairing_attempts.saturating_add(1);
            if self.failed_pairing_attempts >= MAX_FAILED_PAIRING_ATTEMPTS {
                self.pending_codes.clear();
                self.failed_pairing_attempts = 0;
                if self.save().is_err() {
                    self.record_unsaved_revocation(attempted_codes);
                }
            } else {
                let failed_attempts = self.failed_pairing_attempts;
                if self.save().is_err() {
                    self.record_unsaved_attempts(attempted_codes, failed_attempts);
                }
            }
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
