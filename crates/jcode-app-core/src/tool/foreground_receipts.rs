use std::sync::Arc;

// Subcalls in a batch run on the foreground task. Script hosts must capture
// this observer explicitly. Never propagate the gateway's full task locals.
pub(crate) type ReceiptReporter = Arc<dyn Fn(&anyhow::Error) + Send + Sync>;
tokio::task_local! {
    pub(crate) static FOREGROUND_RECEIPTS: Option<ReceiptReporter>;
}

pub(super) fn current() -> Option<ReceiptReporter> {
    // Direct calls can run outside a foreground task altogether.
    let Ok(reporter) = FOREGROUND_RECEIPTS.try_with(Clone::clone) else {
        return None;
    };
    reporter
}
