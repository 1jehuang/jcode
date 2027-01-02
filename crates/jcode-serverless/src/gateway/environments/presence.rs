//! Current connectivity of direct Cloud resources. Never persist a live bit,
//! and never hold a transport, credential, or client through display metadata.
//! Lookups are only made for the chat's previously observed targets.
use super::*;

type Connections = HashMap<String, HashMap<ExecutionTarget, Weak<AtomicBool>>>;
static ONLINE: LazyLock<StdMutex<Connections>> = LazyLock::new(Default::default);

pub(super) struct Registration {
    scope: String,
    key: ExecutionTarget,
    alive: Weak<AtomicBool>,
}

impl Registration {
    pub(super) fn new(scope: String, key: ExecutionTarget, alive: &Arc<AtomicBool>) -> Self {
        let alive = Arc::downgrade(alive);
        ONLINE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(scope.clone())
            .or_default()
            .insert(key.clone(), alive.clone());
        Self { scope, key, alive }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut online = ONLINE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(links) = online.get_mut(&self.scope)
            && links
                .get(&self.key)
                .is_some_and(|alive| alive.ptr_eq(&self.alive))
        {
            links.remove(&self.key);
            if links.is_empty() {
                online.remove(&self.scope);
            }
        }
    }
}

pub(super) struct Mobile {
    chat: String,
    account: String,
}

impl Mobile {
    pub(super) fn for_chat(tenant: &TenantId, id: &str) -> Self {
        Self {
            chat: tenant.session_key(&format!("mobile::{id}")),
            account: tenant.session_key("mobile::*"),
        }
    }

    pub(super) fn connected(&self, key: &ExecutionTarget) -> bool {
        let online = ONLINE.lock().unwrap_or_else(|e| e.into_inner());
        [&self.chat, &self.account].into_iter().any(|scope| {
            online
                .get(scope)
                .and_then(|links| links.get(key))
                .and_then(Weak::upgrade)
                .is_some_and(|alive| alive.load(Ordering::Acquire))
        })
    }
}
