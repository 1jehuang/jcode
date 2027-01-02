use super::{SlowFrameHistory, reset_frame_perf_stats, set_last_chat_scrollbar_visible};
use std::rc::Rc;
use std::sync::Mutex;

thread_local! {
    static HISTORY: Rc<Mutex<SlowFrameHistory>> = Default::default();
}

pub(super) fn slow_frame_history() -> Rc<Mutex<SlowFrameHistory>> {
    HISTORY.with(Rc::clone)
}

pub(crate) fn clear_slow_frame_history_for_tests() {
    let history = slow_frame_history();
    *history
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = SlowFrameHistory::default();
    reset_frame_perf_stats();
    set_last_chat_scrollbar_visible(false);
}
