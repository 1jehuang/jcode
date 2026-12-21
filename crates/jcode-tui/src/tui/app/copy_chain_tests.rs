use super::run_copy_chain;
use std::cell::RefCell;

/// Records the order in which the clipboard writers are invoked, so the
/// ordering contract of [`run_copy_chain`] is pinned by tests: a
/// regression that writes the server-side clipboard before OSC 52 in an
/// SSH session (the original bug) fails here.
struct OrderLog(RefCell<Vec<&'static str>>);

impl OrderLog {
    fn writer(&self, label: &'static str, succeeds: bool) -> impl FnMut() -> bool + '_ {
        let log = &self.0;
        move || {
            log.borrow_mut().push(label);
            succeeds
        }
    }

    fn events(&self) -> Vec<&'static str> {
        self.0.borrow().clone()
    }
}

#[test]
fn ssh_session_writes_osc52_first_then_local() {
    let log = OrderLog(RefCell::new(Vec::new()));
    assert!(run_copy_chain(
        true,
        log.writer("osc52", true),
        log.writer("local", true),
    ));
    assert_eq!(log.events(), ["osc52", "local"]);
}

#[test]
fn ssh_session_still_writes_local_when_osc52_fails() {
    let log = OrderLog(RefCell::new(Vec::new()));
    assert!(run_copy_chain(
        true,
        log.writer("osc52", false),
        log.writer("local", true),
    ));
    assert_eq!(log.events(), ["osc52", "local"]);
}

#[test]
fn ssh_session_reports_failure_when_both_writers_fail() {
    let log = OrderLog(RefCell::new(Vec::new()));
    assert!(!run_copy_chain(
        true,
        log.writer("osc52", false),
        log.writer("local", false),
    ));
    assert_eq!(log.events(), ["osc52", "local"]);
}

#[test]
fn local_session_prefers_native_clipboard_and_skips_osc52() {
    let log = OrderLog(RefCell::new(Vec::new()));
    assert!(run_copy_chain(
        false,
        log.writer("osc52", true),
        log.writer("local", true),
    ));
    // A working native clipboard must not emit terminal escape sequences.
    assert_eq!(log.events(), ["local"]);
}

#[test]
fn local_session_falls_back_to_osc52_when_native_fails() {
    let log = OrderLog(RefCell::new(Vec::new()));
    assert!(run_copy_chain(
        false,
        log.writer("osc52", true),
        log.writer("local", false),
    ));
    assert_eq!(log.events(), ["local", "osc52"]);
}

#[test]
fn local_session_reports_failure_when_both_writers_fail() {
    let log = OrderLog(RefCell::new(Vec::new()));
    assert!(!run_copy_chain(
        false,
        log.writer("osc52", false),
        log.writer("local", false),
    ));
    assert_eq!(log.events(), ["local", "osc52"]);
}
