//! Read-only Fargate dashboard, separate from gateway sessions and their credentials.
use super::*;
use ecs::{Phase, Task};
use std::thread::JoinHandle;

mod ecs;
mod render;
#[cfg(test)]
mod tests;

const FILTERS: [&str; 3] = ["All", "Live", "Stopped"];
const REFRESH: Duration = Duration::from_secs(10);

pub(super) const HELP: &str = "Jcode Sandbox Dashboard (jcode-sandbox-tui)

  jcode-sandbox-tui                read-only ECS tasks in jcode-execution (us-east-1)
  jcode-sandbox-tui --demo         offline sample, no AWS or gateway requests
  jcode-sandbox-tui --dump [WxH]   print one frame and exit (default 120x34)

Also reachable as `jcode-serverless-tui --sandbox`.
Requires AWS CLI access to ecs:ListTasks and ecs:DescribeTasks for live reads.
Keys: j/k task · h/l filter · enter details · r refresh · q quit";

pub(super) fn requested(args: &[String]) -> bool {
    args.iter().any(|a| a == "--sandbox")
        || std::env::args_os().next().is_some_and(|path| {
            std::path::Path::new(&path)
                .file_stem()
                .is_some_and(|name| name == "jcode-sandbox-tui")
        })
}

#[derive(Default)]
struct Dashboard {
    demo: bool,
    tasks: Vec<Task>,
    updated: Option<u64>,
    error: Option<&'static str>,
}

impl Dashboard {
    fn rows(&self, filter: usize) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(move |t| match filter {
            1 => t.phase != Phase::Stopped,
            2 => t.phase == Phase::Stopped,
            _ => true,
        })
    }

    fn update(&mut self, view: &mut View, result: ecs::Read<Vec<Task>>, now: u64) {
        let tasks = match result {
            Ok(tasks) => tasks,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        let filter = view.tabs[0];
        let old = self.rows(filter).nth(view.cursor[0]).map(|t| t.id.clone());
        self.tasks = tasks;
        self.updated = Some(now);
        self.error = None;
        // An arriving or just-stopped task can reorder the list during inspection.
        view.cursor[0] = old
            .and_then(|id| self.rows(filter).position(|t| t.id == id))
            .unwrap_or_else(|| view.cursor[0].min(self.rows(filter).count().saturating_sub(1)));
    }

    fn on_key(&self, view: &mut View, key: event::KeyEvent, refresh: &mut bool) -> bool {
        let last = self.rows(view.tabs[0]).count().saturating_sub(1);
        match key.code {
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                view.tabs[0] = (view.tabs[0] + 1) % FILTERS.len();
                view.cursor[0] = 0;
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                view.tabs[0] = (view.tabs[0] + FILTERS.len() - 1) % FILTERS.len();
                view.cursor[0] = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                view.cursor[0] = view.cursor[0].saturating_add(1).min(last)
            }
            KeyCode::Up | KeyCode::Char('k') => view.cursor[0] = view.cursor[0].saturating_sub(1),
            KeyCode::Home => view.cursor[0] = 0,
            KeyCode::End => view.cursor[0] = last,
            KeyCode::Enter | KeyCode::Char('z') => view.zoom = !view.zoom,
            KeyCode::Esc if view.zoom => view.zoom = false,
            KeyCode::Char('r') => *refresh = !self.demo,
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return false,
            _ => {}
        }
        true
    }
}

pub(super) fn run(demo: bool, size: Option<(u16, u16)>) -> Result<()> {
    let mut dashboard = Dashboard {
        demo,
        ..Default::default()
    };
    if let Some((w, h)) = size {
        let mut view = View::default();
        let result = if demo {
            ecs::demo(now_unix_s())
        } else {
            ecs::fetch()
        };
        dashboard.update(&mut view, result, now_unix_s());
        let frame = dump_frame(w, h, |f| render::draw(f, &dashboard, &view, false))?;
        print!("{frame}");
        if let Some(error) = dashboard.error {
            anyhow::bail!("{error}");
        }
        return Ok(());
    }

    let (mut screen, mut view) = runtime::Screen::open()?;
    view.tabs[0] %= FILTERS.len();
    if demo {
        let now = now_unix_s();
        dashboard.update(&mut view, ecs::demo(now), now);
    }
    // At most one read in flight, including when the operator presses r repeatedly.
    let mut pending: Option<JoinHandle<ecs::Read<Vec<Task>>>> = None;
    let mut next = Instant::now();
    let mut next_draw = next;
    let mut dirty = true;
    loop {
        if screen.reload(&view)?.is_some() {
            dashboard.error = Some("Dashboard reload failed");
            dirty = true;
        }
        if let Some(job) = pending.take_if(|job| job.is_finished()) {
            let result = job.join().unwrap_or(Err("Sandbox reader stopped"));
            dashboard.update(&mut view, result, now_unix_s());
            next = Instant::now() + REFRESH;
            dirty = true;
        }
        if !demo && pending.is_none() && Instant::now() >= next {
            pending = Some(std::thread::spawn(ecs::fetch));
            dirty = true;
        }
        if dirty || Instant::now() >= next_draw {
            screen
                .terminal
                .draw(|f| render::draw(f, &dashboard, &view, pending.is_some()))?;
            next_draw = Instant::now() + Duration::from_secs(1);
        }
        let mut wait = next_draw.saturating_duration_since(Instant::now());
        if pending.is_some() {
            wait = wait.min(Duration::from_millis(50));
        } else if !demo {
            wait = wait.min(next.saturating_duration_since(Instant::now()));
        }
        let input = runtime::Input::read(wait)?;
        dirty = input.resized;
        for key in input.keys {
            let before = view;
            let mut refresh = false;
            if !dashboard.on_key(&mut view, key, &mut refresh) {
                return screen.close();
            }
            dirty |= view != before;
            if refresh {
                next = Instant::now();
            }
        }
    }
}
