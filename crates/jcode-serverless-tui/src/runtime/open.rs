//! Opening a replay can involve two slow reads. Leave terminal ownership on
//! the UI thread until the first redacted session is ready for the viewer.
use super::*;
use serde_json::Value;
use std::thread::JoinHandle;

type Refresh = Box<dyn FnMut() -> Result<Value> + Send>;

struct Request {
    session: String,
    refresh: Refresh,
}

impl Request {
    fn start(mut self) -> JoinHandle<Result<Ready>> {
        std::thread::spawn(move || {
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

#[derive(Default)]
pub(super) struct Loader {
    running: Option<JoinHandle<Result<Ready>>>,
    cancelled: bool,
    queued: Option<Request>,
}

impl Loader {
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
            self.running = Some(request.start());
        }
        Some(notice)
    }

    pub fn poll(&mut self) -> Option<Result<Ready>> {
        let job = self.running.take_if(|j| j.is_finished())?;
        let result = job
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Replay reader stopped")));
        if std::mem::take(&mut self.cancelled) {
            self.running = self.queued.take().map(Request::start);
            return None;
        }
        Some(result)
    }
}
