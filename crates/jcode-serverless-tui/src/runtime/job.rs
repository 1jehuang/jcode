//! One result per background read. Publish it before waking the terminal:
//! checking JoinHandle::is_finished immediately after a wake can miss it.
use std::sync::mpsc;
use std::task::Waker;

pub(crate) struct Job<T>(mpsc::Receiver<T>);

impl<T: Send + 'static> Job<T> {
    pub fn spawn(waker: &Waker, task: impl FnOnce() -> T + Send + 'static) -> Self {
        let wake = waker.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            if tx.send(task()).is_ok() {
                wake.wake();
            }
        });
        Self(rx)
    }

    pub fn take(job: &mut Option<Self>, stopped: impl FnOnce() -> T) -> Option<T> {
        let result = match job.as_ref()?.0.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => stopped(),
        };
        *job = None;
        Some(result)
    }
}
