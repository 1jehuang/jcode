//! Purpose: Define the serialized scheduled delivery journal data contract below its services.
//! Invariants: Preserve flattened legacy item fields, default pending state and exact tagged state serde; perform no I/O or journal mutations.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/delivery_types.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── external: chrono [runtime]
//! ├── external: serde [runtime]
//! └── external: serde_json [test]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/ambient/delivery_types.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/delivery.rs
//! └── crates/jcode-app-core/src/ambient/persistence.rs

use super::ScheduledItem;
use chrono::Utc;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DeliveryState {
    #[default]
    Pending,
    Claimed {
        token: String,
    },
    Delivering {
        token: String,
    },
    Uncertain {
        error: String,
    },
    Retry {
        error: String,
        retry_at: chrono::DateTime<Utc>,
    },
    Delivered {
        at: chrono::DateTime<Utc>,
    },
    Cancelled {
        at: chrono::DateTime<Utc>,
    },
}

impl DeliveryState {
    pub fn active(&self) -> bool {
        !matches!(self, Self::Delivered { .. } | Self::Cancelled { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct DeliveryRecord {
    #[serde(flatten)]
    pub item: ScheduledItem,
    #[serde(default)]
    pub delivery: DeliveryState,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn delivery_state_wire_contract_is_unchanged() {
        let at = "2026-11-30T13:00:00Z".parse().unwrap();
        let cases = [
            (DeliveryState::Pending, json!({"state": "pending"})),
            (
                DeliveryState::Claimed {
                    token: "claim".into(),
                },
                json!({"state": "claimed", "token": "claim"}),
            ),
            (
                DeliveryState::Delivering {
                    token: "claim".into(),
                },
                json!({"state": "delivering", "token": "claim"}),
            ),
            (
                DeliveryState::Uncertain {
                    error: "unknown".into(),
                },
                json!({"state": "uncertain", "error": "unknown"}),
            ),
            (
                DeliveryState::Retry {
                    error: "offline".into(),
                    retry_at: at,
                },
                json!({"state": "retry", "error": "offline", "retry_at": "2026-11-30T13:00:00Z"}),
            ),
            (
                DeliveryState::Delivered { at },
                json!({"state": "delivered", "at": "2026-11-30T13:00:00Z"}),
            ),
            (
                DeliveryState::Cancelled { at },
                json!({"state": "cancelled", "at": "2026-11-30T13:00:00Z"}),
            ),
        ];
        for (state, wire) in cases {
            assert_eq!(serde_json::to_value(&state).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<DeliveryState>(wire).unwrap(),
                state
            );
        }
        assert_eq!(DeliveryState::default(), DeliveryState::Pending);
    }

    #[test]
    fn legacy_flattened_record_defaults_to_pending() {
        let wire = json!({
            "id": "legacy", "scheduled_for": "2026-11-30T13:00:00Z",
            "context": "kept", "priority": "Normal", "created_by_session": "owner",
            "created_at": "2026-11-30T13:00:00Z"
        });
        let record: DeliveryRecord = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(record.delivery, DeliveryState::Pending);
        let mut expected = wire;
        expected["target"] = json!({"kind": "ambient"});
        expected["delivery"] = json!({"state": "pending"});
        assert_eq!(serde_json::to_value(record).unwrap(), expected);
    }
}
