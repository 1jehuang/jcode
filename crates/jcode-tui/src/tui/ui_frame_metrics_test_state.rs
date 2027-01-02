thread_local! {
    // Per-thread copy of the last body path, so assertions are not clobbered by
    // tests drawing on other threads into the process-global stats.
    static TEST_BODY_LAST: std::cell::RefCell<(String, Option<usize>)> =
        const { std::cell::RefCell::new((String::new(), None)) };
    static TEST_PREPARE_AT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn body_last_path_for_tests() -> (String, Option<usize>) {
    TEST_BODY_LAST.with(|last| last.borrow().clone())
}

fn note_test_body_last(path: Option<&str>, base: Option<usize>) {
    TEST_BODY_LAST.with(|last| {
        let mut last = last.borrow_mut();
        if let Some(path) = path {
            last.0 = path.to_string();
        }
        if base.is_some() {
            last.1 = base;
        }
    });
}

pub(crate) fn prepare_at_calls_for_tests() -> usize {
    TEST_PREPARE_AT_CALLS.get()
}
