//! Purpose: Verify the planning mode request crosses the protocol without losing its ID or session requirement.
//! Invariants: Both planning transitions round-trip and require an attached session.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/planning_mode_tests.rs
//! ├── crates/jcode-protocol/src/transport.rs
//! ├── crates/jcode-protocol/src/wire.rs
//! └── external: serde_json [test]

use crate::{Request, decode_request};

#[test]
fn planning_mode_roundtrips_and_requires_session() {
    for enabled in [false, true] {
        let expected = serde_json::json!({"type":"set_planning_mode","id":71,"enabled":enabled});
        let request = decode_request(&expected.to_string()).unwrap();
        assert_eq!(request.id(), 71);
        assert!(!request.is_lightweight_control_request());
        assert!(
            matches!(&request, Request::SetPlanningMode { enabled: actual, .. } if *actual == enabled)
        );
        assert_eq!(serde_json::to_value(request).unwrap(), expected);
    }
}
