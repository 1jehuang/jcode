//! Read-only niri IPC and local matching. Compositor data is deliberately
//! Deserialize-only. Only the fields of Layout go on the wire.

use super::{Layout, Placement, closures};
use crate::{client_focus, id, process_title, recent_session_index};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU16, NonZeroU64};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::{Duration, timeout};

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod tests;

#[derive(Deserialize)]
struct Workspace {
    id: u64,
    idx: u64,
    output: Option<String>,
    is_active: bool,
}

#[derive(Deserialize)]
struct Window {
    pid: Option<u32>,
    workspace_id: Option<u64>,
    is_focused: bool,
    focus_timestamp: Option<Timestamp>,
    #[serde(skip)]
    focused_at_ms: Option<NonZeroU64>,
    title: Option<String>,
    layout: Option<WindowLayout>,
}

#[derive(Deserialize)]
struct Timestamp {
    secs: u64,
    nanos: u32,
}

/// CLOCK_MONOTONIC pauses during suspend. Convert an event only on first
/// observation, not again with the new wall-clock offset after wake. Keep
/// only timestamps still visible in Niri, not window IDs or session details.
#[derive(Default)]
pub(super) struct FocusTimes(BTreeMap<Duration, NonZeroU64>);

impl FocusTimes {
    fn observe(&mut self, windows: &mut [Window], monotonic: Duration, unix: Duration) {
        let previous = std::mem::take(&mut self.0);
        for window in windows {
            window.focused_at_ms = window.focus_timestamp.as_ref().and_then(|ts| {
                if ts.nanos >= 1_000_000_000 {
                    return None;
                }
                let event = Duration::new(ts.secs, ts.nanos);
                if event.is_zero() || event > monotonic {
                    return None;
                }
                let time = previous.get(&event).copied().or_else(|| {
                    let time = unix.checked_sub(monotonic - event)?;
                    let Ok(millis) = time.as_millis().try_into() else {
                        return None;
                    };
                    NonZeroU64::new(millis)
                })?;
                self.0.insert(event, time);
                Some(time)
            });
        }
    }
}

#[derive(Deserialize)]
struct WindowLayout {
    pos_in_scrolling_layout: Option<[u64; 2]>,
}

#[derive(Deserialize)]
enum Response {
    Windows(Vec<Window>),
    Workspaces(Vec<Workspace>),
}

async fn reply(socket: &mut BufReader<UnixStream>) -> Result<Response> {
    let mut bytes = Vec::new();
    socket
        .take(4 * 1024 * 1024)
        .read_until(b'\n', &mut bytes)
        .await?;
    ensure!(bytes.ends_with(b"\n"), "incomplete niri reply");
    let response: Result<Response, serde::de::IgnoredAny> = serde_json::from_slice(&bytes)?;
    response.map_err(|_| anyhow::anyhow!("niri query failed"))
}

async fn query(path: &Path) -> Result<(Vec<Window>, Vec<Workspace>)> {
    let mut socket = BufReader::new(UnixStream::connect(path).await?);
    socket
        .get_mut()
        .write_all(b"\"Windows\"\n\"Workspaces\"\n")
        .await?;
    match (reply(&mut socket).await?, reply(&mut socket).await?) {
        (Response::Windows(windows), Response::Workspaces(workspaces)) => Ok((windows, workspaces)),
        _ => anyhow::bail!("unexpected niri reply"),
    }
}

pub(super) async fn snapshot(
    path: &Path,
    focus: &mut FocusTimes,
    tracker: &mut closures::Tracker,
) -> Result<Vec<Placement>> {
    let (mut windows, workspaces) = timeout(Duration::from_secs(2), query(path)).await??;
    focus.observe(
        &mut windows,
        jcode_sys::monotonic_clock()?,
        SystemTime::now().duration_since(UNIX_EPOCH)?,
    );
    // Neither /proc nor the session index should block a daemon runtime thread.
    let mut watches = std::mem::take(tracker);
    let (sessions, updated) = tokio::task::spawn_blocking(move || -> Result<_> {
        let clients = client_focus::registered_clients()?;
        let owners = clients
            .iter()
            .map(|(pid, session_id)| (session_id.clone(), client_focus::process_ancestry(*pid)));
        let mut complete = true;
        let mut sessions = placements(&windows, &workspaces, owners, |id| {
            recent_session_index::terminal_title(id).unwrap_or_else(|_| {
                crate::logging::debug("Cannot load session title for niri placement");
                complete = false;
                None
            })
        });
        if complete {
            watches.observe(&mut sessions, &clients, chrono::Utc::now());
        }
        Ok((sessions, watches))
    })
    .await??;
    *tracker = updated;
    Ok(sessions)
}

fn position(window: &Window, workspaces: &[Workspace], outputs: &BTreeSet<&str>) -> Option<Layout> {
    fn coordinate(value: impl TryInto<u16>) -> Option<NonZeroU16> {
        let Ok(value) = value.try_into() else {
            return None;
        };
        NonZeroU16::new(value)
    }
    let workspace_id = window.workspace_id?;
    let ws = workspaces.iter().find(|ws| ws.id == workspace_id)?;
    let output = outputs
        .iter()
        .position(|name| Some(*name) == ws.output.as_deref())?
        + 1;
    let [column, row] = window.layout.as_ref()?.pos_in_scrolling_layout?;
    Some(Layout {
        focused: window.is_focused,
        active: ws.is_active,
        output: coordinate(output)?,
        workspace: coordinate(ws.idx)?,
        column: coordinate(column)?,
        row: coordinate(row)?,
        focused_at_ms: window.focused_at_ms,
    })
}

/// Never use title similarity, PID order, focus or leftover windows to guess.
/// Match the TUI's exact rendered base (including its icon) locally. Metrics
/// and the self-dev suffix can change without changing the session.
fn title_matches(window: &Window, session: &str, title: Option<&str>) -> bool {
    let Some(actual) = window.title.as_deref() else {
        return false;
    };
    let name = process_title::session_name(session);
    let fallback = format!(
        "jcode {}",
        process_title::terminal_session_label(&name, None)
    );
    // The connection indicator replaces the session icon during a live turn.
    [id::session_icon(&name), "🔌", "🌐"].iter().any(|icon| {
        let base = process_title::terminal_window_title(icon, title, Some(&fallback), false);
        let Some(rest) = actual.strip_prefix(&base) else {
            return false;
        };
        let rest = rest.strip_prefix(" [self-dev]").unwrap_or(rest);
        rest.is_empty()
            || [" · +", " · work ~", " · last ~", " · working"]
                .iter()
                .any(|prefix| rest.starts_with(prefix))
    })
}

fn placements(
    windows: &[Window],
    workspaces: &[Workspace],
    clients: impl Iterator<Item = (String, Vec<u32>)>,
    mut title: impl FnMut(&str) -> Option<String>,
) -> Vec<Placement> {
    // niri's workspace and window lists are unordered. Output names never go
    // on the wire. Sorting them gives a stable 1-based ordinal on each scan.
    let outputs = workspaces
        .iter()
        .filter_map(|ws| ws.output.as_deref())
        .filter(|o| !o.is_empty())
        .collect();
    let mut owned = BTreeMap::<_, Vec<_>>::new();
    for window in windows {
        if let Some(pid) = window.pid {
            owned.entry(pid).or_default().push(window);
        }
    }
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (session, ancestry) in clients {
        if super::super::valid_session_id(&session)
            && let Some(pid) = ancestry.iter().find(|pid| owned.contains_key(pid))
        {
            groups.entry(*pid).or_default().push(session);
        }
    }
    let mut sessions = BTreeMap::<String, Option<Layout>>::new();
    for (pid, ids) in groups {
        let windows = &owned[&pid];
        // Shared Kitty processes and terminal tabs require a one-to-one match
        // in both directions, even when only one of the windows is tiled.
        let shared = ids.len() > 1 || windows.len() > 1;
        let candidates: Vec<Vec<usize>> = ids
            .iter()
            .map(|id| {
                if !shared {
                    return vec![0];
                }
                let text = title(id);
                windows
                    .iter()
                    .enumerate()
                    .filter_map(|(i, window)| {
                        title_matches(window, id, text.as_deref()).then_some(i)
                    })
                    .collect()
            })
            .collect();
        for (id, matches) in ids.into_iter().zip(&candidates) {
            let layout = match matches.as_slice() {
                [i] if candidates
                    .iter()
                    .filter(|others| others.contains(i))
                    .count()
                    == 1 =>
                {
                    position(windows[*i], workspaces, &outputs)
                }
                _ => None,
            };
            // One session may be displayed by several clients. Prefer its
            // focused, then active window, with a deterministic tie-break.
            let best = sessions.entry(id).or_default();
            // The most recently focused copy can be on another workspace.
            let last_focus = best
                .and_then(|p| p.focused_at_ms)
                .max(layout.and_then(|p| p.focused_at_ms));
            *best = (*best).max(layout).map(|p| Layout {
                focused_at_ms: last_focus,
                ..p
            });
        }
    }
    sessions
        .into_iter()
        .map(|(session_id, layout)| Placement {
            session_id,
            layout,
            window_closed_at_ms: None,
        })
        .collect()
}
