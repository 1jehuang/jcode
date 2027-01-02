//! Opening a replay can involve two slow reads. Leave terminal ownership on
//! the UI thread until the first redacted session is ready for the viewer.
use super::*;
use serde_json::Value;

type Refresh = Box<dyn FnMut() -> Result<Value> + Send>;

struct Request {
    session: String,
    refresh: Refresh,
}

impl Request {
    fn start(mut self, waker: &Waker) -> Job<Result<Ready>> {
        Job::spawn(waker, move || {
            let file =
                (self.refresh)().with_context(|| format!("View session {}", self.session))?;
            Ok(Ready {
                request: self,
                file,
            })
        })
    }
}

pub(super) struct Ready {
    request: Request,
    file: Value,
}

impl Ready {
    pub fn show(self, screen: &mut Screen) -> Result<()> {
        screen.mode.restore()?;
        let shown = transcript::replay(self.file, &self.request.session, self.request.refresh);
        screen.resume()?;
        shown
    }
}

pub(super) struct Loader {
    running: Option<Job<Result<Ready>>>,
    cancelled: bool,
    queued: Option<Request>,
    waker: Waker,
}

impl Loader {
    pub fn new(waker: Waker) -> Self {
        Self {
            running: None,
            cancelled: false,
            queued: None,
            waker,
        }
    }

    pub fn pending(&self) -> bool {
        self.queued.is_some() || (self.running.is_some() && !self.cancelled)
    }

    pub fn cancel(&mut self) {
        self.cancelled = self.running.is_some();
        self.queued = None;
    }

    pub fn open(
        &mut self,
        displayed: &DashboardState,
        view: &View,
        onboarding: bool,
        shared: &Arc<Mutex<DashboardState>>,
        token: Option<&str>,
    ) -> Option<String> {
        let snap = displayed.snapshot.as_ref()?;
        let (tenant, session) = if onboarding {
            onboarding_dash::selected_session(snap, view)
        } else if view.focus != Panel::Workers {
            None
        } else {
            match view.tabs[0] {
                6 => history::selected_session(&displayed.history, view.cursor[0]),
                errors::TAB => snap.errors.get(view.cursor[0]).map(|&i| {
                    let row = &snap.session_usage[i];
                    (row.tenant_id.clone(), row.session_id.clone())
                }),
                0 | 4 | 5 => session_columns::selected_session(snap, view.cursor[0]),
                _ => None,
            }
        }?;
        if displayed.demo {
            return Some("Replay is unavailable in demo mode".into());
        }
        let title = format!("{} · {session}", snap.email(&tenant));
        let url = displayed.gateway_url.clone();
        let token = token.map(str::to_owned);
        let shared = shared.clone();
        let mut source = transcript::ReplaySource::new(tenant, session.clone());
        let refresh = Box::new(move || {
            let snap = dashboard_lock(&shared).snapshot.clone();
            let info = source.info(snap.as_deref().map(|s| &**s));
            drop(snap);
            let saved = source.fetch(&url, token.as_deref(), &info)?;
            source.to_session(&saved, &title, &info)
        });
        let notice = format!("Loading session {session} · Esc to cancel");
        let request = Request { session, refresh };
        // A cancelled HTTP read can still be finishing. Queue only the latest
        // selection rather than starting unbounded requests on repeated Enter.
        if self.running.is_some() {
            self.queued = Some(request);
        } else {
            self.running = Some(request.start(&self.waker));
        }
        Some(notice)
    }

    pub fn poll(&mut self) -> Option<Result<Ready>> {
        let result = Job::take(&mut self.running, || {
            Err(anyhow::anyhow!("Replay reader stopped"))
        })?;
        if std::mem::take(&mut self.cancelled) {
            self.running = self.queued.take().map(|request| request.start(&self.waker));
            return None;
        }
        Some(result)
    }
}
