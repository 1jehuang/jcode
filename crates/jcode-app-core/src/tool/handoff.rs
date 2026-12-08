//! The outer executor owns backgrounding, including nested batch subcalls.
use jcode_agent_runtime::InterruptSignal;
use std::future::Future;

#[derive(Clone)]
pub(crate) struct OuterOwner {
    task: tokio::sync::watch::Receiver<Option<String>>,
    handoff: Option<InterruptSignal>,
}

tokio::task_local! {
    static OUTER_OWNER: OuterOwner;
}

pub(crate) fn current_owner() -> Option<OuterOwner> {
    OUTER_OWNER
        .try_with(|owner| Some(owner.clone()))
        .unwrap_or(None)
}

pub(crate) fn scope_with_owner<F: Future>(
    owner: OuterOwner,
    call: F,
) -> impl Future<Output = F::Output> {
    OUTER_OWNER.scope(owner, call)
}

pub(crate) fn scope_with_task<F: Future>(
    call: F,
    handoff: InterruptSignal,
) -> (
    tokio::sync::watch::Sender<Option<String>>,
    impl Future<Output = F::Output>,
) {
    let (task, owner) = tokio::sync::watch::channel(None);
    (
        task,
        scope_with_owner(
            OuterOwner {
                task: owner,
                handoff: Some(handoff),
            },
            call,
        ),
    )
}

#[cfg(test)]
pub(crate) fn scope<F: Future>(call: F) -> impl Future<Output = F::Output> {
    let owner = match current_owner() {
        Some(owner) => owner,
        None => OuterOwner {
            task: tokio::sync::watch::channel(None).1,
            handoff: None,
        },
    };
    scope_with_owner(owner, call)
}

pub(crate) fn has_outer_owner() -> bool {
    OUTER_OWNER.try_with(|_| ()).is_ok()
}

pub(crate) fn can_request_handoff() -> bool {
    OUTER_OWNER
        .try_with(|owner| owner.handoff.is_some())
        .unwrap_or(false)
}

pub(crate) fn request_handoff() -> bool {
    OUTER_OWNER
        .try_with(|owner| {
            let Some(signal) = &owner.handoff else {
                return false;
            };
            if owner.task.borrow().is_none() && !signal.is_set() {
                signal.fire();
            }
            true
        })
        .unwrap_or(false)
}

/// Attach to the existing task only after its outer executor promotes it.
pub(crate) fn on_backgrounded<F, Fut>(attach: F)
where
    F: FnOnce(String) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let Some(mut owner) = current_owner() else {
        return;
    };
    tokio::spawn(async move {
        loop {
            let task_id = owner.task.borrow_and_update().clone();
            if let Some(task_id) = task_id {
                attach(task_id).await;
                return;
            }
            if owner.task.changed().await.is_err() {
                return;
            }
        }
    });
}

pub(crate) const BACKGROUND_WAIT_GUIDANCE: &str = "Meanwhile, work on anything that does not depend on its result. Do not start a second copy or change inputs it is still using.";

/// What a backgrounded task's reply tells the model about its completion.
pub(crate) fn background_delivery_notice(wake: bool) -> &'static str {
    if wake {
        "You will be notified when it completes. Do not poll or sleep while waiting."
    } else {
        "You will not be notified when it completes; check on it with `bg` when you need its result."
    }
}
