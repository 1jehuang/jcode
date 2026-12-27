//! Cross-generation usage for authenticated status only. The lease holder's
//! accounting ledger must never be updated by a poll.
use super::{SessionUsageSnapshot, read_record};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::SystemTime,
};

#[derive(Clone)]
pub(in crate::gateway) struct Projection {
    changes: Arc<Mutex<Changes>>,
    // Copied along with the snapshot. Never wait on the observer under the
    // metrics lock, including when a local write fails.
    pub(super) unsaved: BTreeSet<String>,
}

impl Projection {
    pub(super) fn new(dir: &Path) -> Self {
        Self {
            changes: Arc::new(Mutex::new(Changes::start(dir))),
            unsaved: BTreeSet::new(),
        }
    }

    pub(super) fn apply(self, dir: &Path, rows: &mut Vec<SessionUsageSnapshot>) {
        fn key(row: &SessionUsageSnapshot) -> (&str, &str) {
            (&row.tenant_id, &row.session_id)
        }
        let mut changes = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        changes.refresh(dir);
        // The ledger prefix is ordered by (tenant, session). Batch new rows
        // rather than repeatedly shifting the vector after a cold start.
        let known = rows.len();
        let time = |r: &SessionUsageSnapshot| r.last_error.as_ref().map(|e| e.at_unix_s);
        for (name, (_, disk)) in &changes.rows {
            match rows[..known].binary_search_by(|r| key(r).cmp(&key(disk))) {
                Ok(i) if &rows[i] == disk => {}
                Ok(i) => {
                    // On ties the atomic replacement wins, unless the local
                    // occurrence never made it to disk.
                    if time(disk) > time(&rows[i])
                        || (time(disk) == time(&rows[i]) && !self.unsaved.contains(name))
                    {
                        rows[i] = disk.clone();
                    }
                }
                Err(_) => rows.push(disk.clone()),
            }
        }
        if rows.len() != known {
            rows.sort_unstable_by(|a, b| key(a).cmp(&key(b)));
        }
    }
}

type Stamp = (SystemTime, u64, u64);

fn stamp(meta: &fs::Metadata) -> Option<Stamp> {
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        if meta.is_file() && meta.nlink() != 1 {
            return None;
        }
        meta.ino()
    };
    #[cfg(not(unix))]
    let inode = 0;
    // Without a modification time we cannot reuse this cached entry.
    let Ok(modified) = meta.modified() else {
        return None;
    };
    Some((modified, meta.len(), inode))
}

fn record_file(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[derive(Default)]
struct Changes {
    #[cfg(target_os = "linux")]
    watch: Option<std::os::fd::OwnedFd>,
    generation: Option<Stamp>,
    rows: BTreeMap<String, (Option<Stamp>, SessionUsageSnapshot)>,
}

impl Changes {
    // Subscribe before reading the directory, including the startup scan.
    fn start(dir: &Path) -> Self {
        let generation = match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() => stamp(&meta),
            _ => None,
        };
        Self {
            #[cfg(target_os = "linux")]
            // Exhausting a kernel watch limit still permits portable scans.
            watch: match generation.map(|_| linux::watch(dir)) {
                Some(Ok(fd)) => Some(fd),
                _ => None,
            },
            generation,
            rows: BTreeMap::new(),
        }
    }

    fn refresh(&mut self, dir: &Path) {
        #[cfg(target_os = "linux")]
        if let Some(fd) = &self.watch {
            if let Some(names) = linux::changed(fd) {
                for name in names {
                    self.rows.remove(&name);
                    if let Some(record) = read_record(dir, &name) {
                        self.rows.insert(name, (None, record.row));
                    }
                }
                return;
            }
            // Lost watch or queue overflow. Reattach before resynchronizing.
            self.generation = None;
        }

        // Portable fallback. Writers replace files atomically, so only list
        // a changed directory, and only decode newly replaced records.
        let mut next = Self::start(dir);
        if next.generation.is_some() && next.generation == self.generation {
            next.rows = std::mem::take(&mut self.rows);
            *self = next;
            return;
        }
        let Some(Ok(entries)) = next.generation.map(|_| fs::read_dir(dir)) else {
            *self = Self::default();
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|n| record_file(n)) else {
                continue;
            };
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let current = stamp(&meta);
            if let Some(old) = self
                .rows
                .remove(name)
                .filter(|(s, _)| s.is_some() && *s == current)
            {
                next.rows.insert(name.to_owned(), old);
            } else if let Some(record) = read_record(dir, name) {
                next.rows.insert(name.to_owned(), (current, record.row));
            }
        }
        *self = next;
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags as W};
    use std::{mem::MaybeUninit, os::fd::OwnedFd};

    pub(super) fn watch(dir: &Path) -> rustix::io::Result<OwnedFd> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        let writes = W::MOVE | W::CLOSE_WRITE | W::CREATE | W::DELETE | W::ATTRIB;
        let flags = writes | W::ONLYDIR | W::DONT_FOLLOW | W::MOVE_SELF | W::DELETE_SELF;
        inotify::add_watch(&fd, dir, flags)?;
        Ok(fd)
    }

    pub(super) fn changed(fd: &OwnedFd) -> Option<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        let mut buf = [MaybeUninit::uninit(); 8192];
        let mut events = inotify::Reader::new(fd, &mut buf);
        // Directory invalidation and queue overflow have no child name.
        // Bound the drain even if writers keep the queue perpetually full.
        for _ in 0..65536 {
            match events.next() {
                Ok(event) => {
                    if let Ok(name) = event.file_name()?.to_str()
                        && record_file(name)
                    {
                        names.insert(name.to_owned());
                    }
                }
                Err(rustix::io::Errno::AGAIN) => return Some(names),
                Err(_) => return None,
            }
        }
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn hot_polls_read_only_changed_files() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    let tmp = tempfile::tempdir().unwrap();
    let mut owner = super::UsageRecords::load(tmp.path());
    for tenant in ["a", "b", "c"] {
        owner.submitted(tenant, "same", "initial", None, None, None);
    }
    let mut changes = Changes::start(&owner.dir);
    if changes.watch.is_none() {
        return; // Kernel watch limit reached: only the portable fallback is available.
    }
    let reads = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&reads, &owner.dir, WatchFlags::ACCESS).unwrap();
    changes.refresh(&owner.dir);
    assert!(linux::changed(&reads).unwrap().is_empty());
    owner.served_error("b", "same", "502", "changed");
    changes.refresh(&owner.dir);
    let name = super::record_name("b", "same");
    assert!(changes.rows[&name].1.last_error.is_some());
    assert_eq!(linux::changed(&reads).unwrap(), BTreeSet::from([name]));
    changes.refresh(&owner.dir);
    assert!(linux::changed(&reads).unwrap().is_empty());
}
