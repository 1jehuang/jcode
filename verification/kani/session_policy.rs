//! Standalone harnesses include production code, not a hand-copied model.
#![allow(dead_code)]

#[path = "../../crates/jcode-app-core/src/session_policy.rs"]
mod policy;

#[kani::proof]
fn replacement_preserves_mode_for_every_startup_default() {
    let current_serverless: bool = kani::any();
    let default_serverless: bool = kani::any();
    let flag = policy::reexec_runtime_arg(current_serverless);
    let explicit_serverless = flag == "--serverless";
    let explicit_local = flag == "--no-serverless";
    assert!(
        explicit_serverless != explicit_local,
        "replacement mode is explicit"
    );
    let after = explicit_serverless
        || policy::should_default_to_serverless(
            explicit_serverless,
            explicit_local,
            false,
            false,
            || default_serverless,
        );
    assert!(
        after == current_serverless,
        "replacement preserves runtime mode"
    );
}

#[kani::proof]
fn startup_defaults_respect_all_explicit_routes() {
    let serverless: bool = kani::any();
    let local: bool = kani::any();
    let command: bool = kani::any();
    let socket: bool = kani::any();
    let default: bool = kani::any();
    let mut callback_called = false;
    let result = policy::should_default_to_serverless(serverless, local, command, socket, || {
        callback_called = true;
        default
    });
    if serverless || local || command || socket {
        assert!(!result, "explicit routes suppress startup defaults");
        assert!(!callback_called, "explicit routes never load defaults");
    } else {
        assert!(callback_called);
        assert!(result == default);
    }
}

/// Check missing, empty, matching and distinct label equality classes. The
/// routing predicate only observes Option presence and string equality. These
/// representatives exercise those branches, not arbitrary-length UTF-8 parsing.
#[kani::proof]
fn saved_local_account_must_match_before_a_turn() {
    let expected_class: u8 = kani::any();
    let observed_class: u8 = kani::any();
    kani::assume(expected_class < 4 && observed_class < 4);
    fn label(class: u8) -> Option<&'static str> {
        match class {
            0 => None,
            1 => Some(""),
            2 => Some("otter"),
            _ => Some("other"),
        }
    }
    let expected = label(expected_class);
    let observed = label(observed_class);
    let byok: bool = kani::any();
    let blocked = policy::saved_account_mismatch(expected, observed, byok);
    match expected {
        Some(pin) if !byok => {
            if observed == Some(pin) {
                assert!(!blocked, "matching local account may proceed");
            } else {
                assert!(blocked, "mismatched local account must block");
            }
        }
        _ => assert!(
            !blocked,
            "unpinned and remote BYOK follow separate contracts"
        ),
    }
}

/// A passing witness harness documenting the historical bad transition.
/// An old client emitting no flag can choose the new startup default. Merely
/// proving fixed-to-fixed reloads does not prove upgrades from old clients.
#[kani::proof]
fn legacy_reload_can_switch_local_to_serverless() {
    let switched = policy::should_default_to_serverless(false, false, false, false, || true);
    assert!(
        switched,
        "legacy reload has a concrete unsafe upgrade witness"
    );
}
