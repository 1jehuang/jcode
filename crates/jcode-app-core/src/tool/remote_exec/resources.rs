//! On-demand worker headroom. Only fixed-size numeric readings cross the wire.
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::{Semaphore, oneshot};

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Resources {
    busy_percent: Option<u8>,
    logical_cpus: Option<u16>,
    load_1_5_15: Option<[f64; 3]>,
    ram: Capacity,
    disk: Capacity,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Capacity {
    available_bytes: Option<u64>,
    total_bytes: Option<u64>,
}

pub(super) async fn snapshot(working_dir: Option<PathBuf>) -> Resources {
    let (host, busy_percent, disk) = tokio::join!(
        tokio::task::spawn_blocking(host_resources),
        cpu_busy(),
        disk_space(working_dir),
    );
    Resources {
        busy_percent,
        disk: disk.unwrap_or_else(Capacity::default),
        ..host.unwrap_or_else(|_| {
            crate::logging::debug("Worker host resource probe failed");
            Resources::default()
        })
    }
}

fn host_resources() -> Resources {
    let (available, total) = crate::perf::detect_memory();
    let bytes = |mib: u64| mib.checked_mul(1024 * 1024);
    Resources {
        logical_cpus: match std::thread::available_parallelism() {
            Ok(n) if n.get() <= u16::MAX as usize => Some(n.get() as u16),
            _ => None,
        },
        #[cfg(all(unix, not(target_os = "android")))]
        load_1_5_15: jcode_sys::loadavg().filter(valid_load),
        ram: Capacity {
            available_bytes: available.and_then(bytes),
            total_bytes: total.and_then(bytes),
        },
        ..Resources::default()
    }
}

fn valid_load(load: &[f64; 3]) -> bool {
    // Linux has at most 2^22 task IDs. Also excludes non-finite values.
    load.iter().all(|v| (0.0..=4_194_304.0).contains(v))
}

#[cfg(target_os = "linux")]
async fn cpu_busy() -> Option<u8> {
    async fn ticks() -> Option<[u64; 8]> {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let Ok(file) = tokio::fs::File::open("/proc/stat").await else {
            return None;
        };
        match BufReader::new(file).lines().next_line().await {
            Ok(Some(line)) => parse_ticks(&line),
            _ => None,
        }
    }
    let before = ticks().await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    busy_delta(before, ticks().await?)
}

#[cfg(not(target_os = "linux"))]
async fn cpu_busy() -> Option<u8> {
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_ticks(line: &str) -> Option<[u64; 8]> {
    let mut fields = line.split_ascii_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    // guest and guest_nice are already included in user and nice.
    let mut ticks = [0; 8];
    for tick in &mut ticks {
        let Ok(value) = fields.next()?.parse() else {
            return None;
        };
        *tick = value;
    }
    Some(ticks)
}

#[cfg(any(target_os = "linux", test))]
fn busy_delta(before: [u64; 8], after: [u64; 8]) -> Option<u8> {
    let (mut busy, mut total) = (0_u128, 0_u128);
    for (i, (start, end)) in before.into_iter().zip(after).enumerate() {
        let delta = u128::from(end.checked_sub(start)?);
        total += delta;
        if !matches!(i, 3 | 4) {
            // exclude idle and iowait
            busy += delta;
        }
    }
    // busy is a subset of total, so the rounded percentage fits in u8.
    Some((100 * busy + total / 2).checked_div(total)? as u8)
}

async fn disk_space(working_dir: Option<PathBuf>) -> Option<Capacity> {
    // A stuck network mount must not occupy Tokio's blocking pool or hold up
    // shutdown. Keep the one permit in the detached thread even after timeout.
    static DISK: Semaphore = Semaphore::const_new(1);
    let Ok(permit) = DISK.try_acquire() else {
        return None;
    };
    let (tx, rx) = oneshot::channel();
    if std::thread::Builder::new()
        .spawn(move || {
            let _permit = permit;
            let path = working_dir.as_deref().unwrap_or(Path::new("."));
            if tx.send(read_disk(path)).is_err() {
                crate::logging::debug("Disk sample completed after its deadline");
            }
        })
        .is_err()
    {
        return None;
    }
    let Ok(Ok(Ok((available, total)))) = tokio::time::timeout(Duration::from_millis(250), rx).await
    else {
        return None;
    };
    Some(Capacity {
        available_bytes: Some(available),
        total_bytes: Some(total),
    })
}

fn read_disk(path: &Path) -> std::io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        jcode_sys::statvfs_space(&path)
    }
    #[cfg(windows)]
    {
        jcode_sys::windows::disk_space(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

impl fmt::Display for Capacity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let gib = |bytes: u64| bytes as f64 / (1_u64 << 30) as f64;
        match (self.available_bytes, self.total_bytes) {
            (_, Some(0 | u64::MAX)) | (Some(u64::MAX), _) => f.write_str("unavailable"),
            (Some(a), Some(t)) if a <= t => write!(f, "{:.1}/{:.1} GiB available", gib(a), gib(t)),
            (Some(a), None) => write!(f, "{:.1} GiB available", gib(a)),
            (None, Some(t)) => write!(f, "{:.1} GiB total (availability unknown)", gib(t)),
            _ => f.write_str("unavailable"),
        }
    }
}

impl fmt::Display for Resources {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut cpu = Vec::with_capacity(3);
        if let Some(busy) = self.busy_percent.filter(|&v| v <= 100) {
            cpu.push(format!("{busy}% busy"));
        }
        if let Some(count) = self.logical_cpus.filter(|&n| n > 0) {
            cpu.push(format!("{count} logical"));
        }
        if let Some([a, b, c]) = self.load_1_5_15.filter(valid_load) {
            cpu.push(format!("load 1/5/15m {a:.2}/{b:.2}/{c:.2}"));
        }
        if cpu.is_empty() {
            cpu.push("unavailable".into());
        }
        write!(
            f,
            "CPU: {} | RAM: {} | Disk: {}",
            cpu.join(", "),
            self.ram,
            self.disk
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cpu_delta_skips_guests_and_rejects_resets() {
        let before = parse_ticks("cpu  10 0 0 100 2 0 0 0 1 0").unwrap();
        let after = parse_ticks("cpu  12 0 0 105 5 0 0 0 3 0").unwrap();
        assert_eq!(busy_delta(before, after), Some(20));
        assert_eq!(busy_delta(before, before), None);
        assert_eq!(busy_delta(before, [9, 0, 0, 200, 2, 0, 0, 0]), None);
        assert_eq!(busy_delta([0; 8], [u64::MAX; 8]), Some(75));
        assert!(parse_ticks("cpu0 1 2 3 4 5 6 7 8").is_none());
        assert!(parse_ticks("cpu 1 2").is_none());
    }

    #[test]
    fn numeric_readings_render_as_one_line() {
        let r: Resources = serde_json::from_value(json!({
            "busy_percent": 12, "logical_cpus": 16, "load_1_5_15": [0.25, 1.5, 2.0],
            "ram": {"available_bytes": 22_u64 << 30, "total_bytes": 32_u64 << 30},
            "disk": {"available_bytes": 0, "total_bytes": 512_u64 << 30},
        }))
        .unwrap();
        assert_eq!(
            r.to_string(),
            "CPU: 12% busy, 16 logical, load 1/5/15m 0.25/1.50/2.00 | RAM: 22.0/32.0 GiB available | Disk: 0.0/512.0 GiB available"
        );
    }

    #[test]
    fn partial_and_invalid_readings_never_fabricate_headroom() {
        let mut r: Resources = serde_json::from_value(json!({
            "busy_percent": 101, "logical_cpus": 0, "load_1_5_15": [0, -1, 2],
            "ram": {"total_bytes": 8_u64 << 30},
            "disk": {"available_bytes": 10, "total_bytes": 9},
        }))
        .unwrap();
        assert_eq!(
            r.to_string(),
            "CPU: unavailable | RAM: 8.0 GiB total (availability unknown) | Disk: unavailable"
        );
        r.ram.total_bytes = Some(0);
        r.load_1_5_15 = Some([f64::INFINITY, 0.0, 0.0]);
        assert_eq!(r.to_string(), Resources::default().to_string());
        assert!(
            serde_json::from_value::<Resources>(json!({"disk":{"path":"unexpected"}})).is_err()
        );
        assert!(serde_json::from_value::<Resources>(json!({"load_1_5_15":[1,2,3,4]})).is_err());
    }
}
