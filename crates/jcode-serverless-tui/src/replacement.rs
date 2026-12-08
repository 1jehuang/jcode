//! Linux dashboard executable handoff. Only follow a launcher verified to name this image.
use crate::View;
use std::{
    env, fs, io,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const VIEW: &str = "JCODE_SERVERLESS_TUI_REEXEC_VIEW";
type Id = (u64, u64);
fn identity(path: &Path) -> Option<Id> {
    let Ok(m) = fs::metadata(path) else {
        return None;
    };
    m.is_file().then_some((m.dev(), m.ino()))
}

pub(super) struct Watch {
    path: PathBuf,
    running: Id,
    attempted: Option<Id>,
    next: Instant,
}
impl Watch {
    pub(super) fn start() -> Option<Self> {
        let running = identity(Path::new("/proc/self/exe"))?;
        let arg = PathBuf::from(env::args_os().next()?);
        let launcher = if arg.components().count() > 1 || arg.is_absolute() {
            Some(arg)
        } else {
            env::var_os("PATH").as_ref().and_then(|path| {
                env::split_paths(path)
                    .map(|d| d.join(&arg))
                    .find(|p| identity(p) == Some(running))
            })
        };
        let path = match launcher.filter(|p| identity(p) == Some(running)) {
            Some(path) => std::path::absolute(path),
            None => env::current_exe(),
        };
        let Ok(path) = path else { return None };
        Some(Self {
            path,
            running,
            attempted: None,
            next: Instant::now(),
        })
    }
    pub(super) fn changed(&mut self) -> bool {
        let now = Instant::now();
        if now < self.next {
            return false;
        }
        self.next = now + Duration::from_secs(1);
        let Some(id) = identity(&self.path) else {
            return false;
        };
        if id == self.running || Some(id) == self.attempted {
            return false;
        }
        self.attempted = Some(id);
        true
    }
    pub(super) fn exec(&self, view: &View) -> io::Error {
        Command::new(&self.path)
            .args(env::args_os().skip(1))
            .env(VIEW, encode(view))
            .exec()
    }
}
fn encode(v: &View) -> String {
    v.scroll.get().to_string()
}
fn decode(s: &str) -> Option<View> {
    let Ok(scroll) = s.parse::<usize>() else {
        return None;
    };
    Some(View {
        scroll: scroll.into(),
    })
}
pub(super) fn saved_view() -> View {
    let Some(saved) = env::var_os(VIEW) else {
        return View::default();
    };
    match saved.to_str().and_then(decode) {
        Some(view) => view,
        None => {
            eprintln!("Invalid saved dashboard view, using the default layout");
            View::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn view_round_trip() {
        let s = "42";
        assert_eq!(encode(&decode(s).unwrap()), s);
        assert!(decode("1,999,3,4,5,1").is_none());
    }
    #[test]
    fn atomic_swap_triggers_once_per_inode() {
        let dir = env::temp_dir().join(format!("jcode-dashboard-swap-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("dashboard");
        fs::write(&path, b"old").unwrap();
        let mut w = Watch {
            running: identity(&path).unwrap(),
            path: path.clone(),
            attempted: None,
            next: Instant::now(),
        };
        assert!(!w.changed());
        let new = dir.join("new");
        fs::write(&new, b"new").unwrap();
        fs::rename(new, path).unwrap();
        w.next = Instant::now();
        assert!(w.changed());
        w.next = Instant::now();
        assert!(!w.changed());
        fs::remove_dir_all(dir).unwrap();
    }
}
