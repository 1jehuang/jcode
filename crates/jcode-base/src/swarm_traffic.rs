//! Best-effort local visualization feed. Never store notification payloads.
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
    time::{Duration, SystemTime},
};

const LIMIT: usize = 256;
const TTL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Flight {
    pub id: String,
    pub from: String,
    pub to: String,
    pub report: bool,
    /// Estimated message tokens, absent on older servers. No payload is retained.
    #[serde(default)]
    pub estimated_tokens: Option<usize>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    at: SystemTime,
    flight: Flight,
}

fn load(file: &File, now: SystemTime) -> io::Result<Vec<Entry>> {
    let mut data = Vec::new();
    file.take(1024 * 1024).read_to_end(&mut data)?;
    let mut entries: Vec<Entry> = serde_json::from_slice(&data).unwrap_or_default();
    entries.retain(|e| now.duration_since(e.at).is_ok_and(|age| age <= TTL));
    Ok(entries)
}

fn append(path: &Path, from: &str, to: &str, report: bool, tokens: usize) -> io::Result<()> {
    use std::io::Seek;
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    let at = SystemTime::now();
    let mut entries = load(&file, at)?;
    entries.push(Entry {
        at,
        flight: Flight {
            id: uuid::Uuid::new_v4().to_string(),
            from: from.into(),
            to: to.into(),
            report,
            estimated_tokens: Some(tokens),
        },
    });
    entries.drain(..entries.len().saturating_sub(LIMIT));
    let bytes = serde_json::to_vec(&entries)?;
    file.rewind()?;
    file.write_all(&bytes)?;
    file.set_len(bytes.len() as u64)
}

pub fn record(from: &str, to: &str, report: bool, message: &str) {
    let tokens = jcode_core::util::estimate_tokens(message).max(usize::from(!message.is_empty()));
    // File contention between local servers must not stall the delivery loop.
    if let (Ok(home), Ok(runtime)) = (
        crate::storage::jcode_dir(),
        tokio::runtime::Handle::try_current(),
    ) {
        let (from, to) = (from.to_owned(), to.to_owned());
        runtime.spawn_blocking(move || {
            let _ = append(&home.join("swarm-traffic.json"), &from, &to, report, tokens);
        });
    }
}

fn snapshot(path: &Path, now: SystemTime) -> io::Result<Vec<Flight>> {
    let file = File::open(path)?;
    file.try_lock_shared().map_err(io::Error::from)?;
    Ok(load(&file, now)?.into_iter().map(|e| e.flight).collect())
}

pub fn recent() -> Vec<Flight> {
    crate::storage::jcode_dir()
        .ok()
        .and_then(|home| snapshot(&home.join("swarm-traffic.json"), SystemTime::now()).ok())
        .unwrap_or_default()
}

#[test]
fn swarm_traffic_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feed");
    std::fs::write(&path, "broken").unwrap();
    append(&path, "a", "b", false, 12).unwrap();
    append(&path, "a", "b", false, 12).unwrap();
    append(&path, "b", "a", true, 2048).unwrap();
    let now = SystemTime::now();
    let all = snapshot(&path, now).unwrap();
    assert_eq!(all, snapshot(&path, now).unwrap());
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].estimated_tokens, Some(12));
    assert_eq!(all[2].estimated_tokens, Some(2048));
    assert_ne!(all[0].id, all[1].id);
    assert!(!all[0].report && all[2].report);
    assert_eq!((all[2].from.as_str(), all[2].to.as_str()), ("b", "a"));
    assert!(
        snapshot(&path, now + TTL + Duration::from_secs(1))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn swarm_traffic_evicts_oldest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("feed");
    let entries: Vec<_> = (0..LIMIT)
        .map(|i| Entry {
            at: SystemTime::now(),
            flight: Flight {
                id: i.to_string(),
                from: "a".into(),
                to: "b".into(),
                report: false,
                estimated_tokens: None,
            },
        })
        .collect();
    std::fs::write(&path, serde_json::to_vec(&entries).unwrap()).unwrap();
    append(&path, "b", "a", true, 2048).unwrap();
    let all = snapshot(&path, SystemTime::now()).unwrap();
    assert_eq!(all.len(), LIMIT);
    assert_eq!(all[0].id, "1");
    assert!(all.last().unwrap().report);
}
