//! Read-only `env status`. Link history belongs to one connection, not a device
//! name. A replacement socket must never inherit latency or resource readings.
use super::*;
use jcode_serverless::gateway::MobileWorkspace;
use std::collections::VecDeque;
use std::sync::OnceLock;
use tokio::time::{Duration, Instant};

const PERIOD: Duration = Duration::from_secs(30);
const WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_SAMPLES: usize = 64;
const DEADLINE: Duration = Duration::from_secs(3);

struct Sample {
    at: Instant,
    rtt: Option<Duration>,
}

pub(super) struct Link {
    connected: Instant,
    // Only installed after this particular peer explicitly offers env.status.v1.
    ping: OnceLock<tokio::sync::Mutex<()>>,
    samples: StdMutex<VecDeque<Sample>>,
}

impl Link {
    pub(super) fn new() -> Self {
        Self {
            connected: Instant::now(),
            ping: Default::default(),
            samples: Default::default(),
        }
    }

    fn recent(&self) -> std::sync::MutexGuard<'_, VecDeque<Sample>> {
        let mut samples = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        while samples.front().is_some_and(|s| s.at.elapsed() > WINDOW) {
            samples.pop_front();
        }
        samples
    }

    pub(super) fn record(&self, started: Instant, answered: bool) {
        let mut samples = self.recent();
        if samples.len() == MAX_SAMPLES {
            samples.pop_front();
        }
        let at = Instant::now();
        samples.push_back(Sample {
            at,
            rtt: answered.then(|| at.saturating_duration_since(started)),
        });
    }

    fn summary(&self) -> String {
        let samples = self.recent();
        let Some(last) = samples.back() else {
            return "Jcode link: no recent probe samples.".into();
        };
        let mut replies = samples.iter().filter_map(|s| s.rtt).collect::<Vec<_>>();
        replies.sort_unstable();
        let ms = |d: Duration| format!("{:.1} ms", d.as_secs_f64() * 1000.0);
        let mut line = format!(
            "Jcode link (last 15 min, this connection): {}/{} replies, latest {} ({}s ago)",
            replies.len(),
            samples.len(),
            last.rtt.map_or_else(|| "missed".into(), ms),
            last.at.elapsed().as_secs()
        );
        if replies.len() >= 2 {
            let count = replies.len();
            let median = (replies[(count - 1) / 2] + replies[count / 2]) / 2;
            let p95 = replies[(count * 95).div_ceil(100) - 1];
            line.push_str(&format!(", median {}, p95 {}", ms(median), ms(p95)));
        }
        if samples.len() >= 2 {
            let recent = samples
                .iter()
                .skip(samples.len().saturating_sub(6))
                .map(|s| s.rtt.map_or_else(|| "miss".into(), ms))
                .collect::<Vec<_>>();
            line.push_str(&format!(
                ". Recent RTT (oldest first): {}",
                recent.join(", ")
            ));
        }
        line
    }
}

impl Client {
    pub(super) fn enable_status(self: &Arc<Self>) {
        if self.link.ping.set(Default::default()).is_err() || self.guest.get().is_some() {
            // A sandbox is checked on demand only. Do not generate idle traffic.
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            // No tool activity, workspace data or strong reference between ticks.
            let mut timer = tokio::time::interval_at(Instant::now() + PERIOD, PERIOD);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                timer.tick().await;
                let Some(client) = weak.upgrade().filter(|c| c.online()) else {
                    return;
                };
                client.ping().await;
            }
        });
    }

    async fn ping(self: &Arc<Self>) {
        let Some(gate) = self.link.ping.get() else {
            return;
        };
        let _guard = gate.lock().await;
        if self
            .link
            .recent()
            .back()
            .is_some_and(|s| s.at.elapsed() < Duration::from_secs(5))
        {
            return;
        }
        let started = Instant::now();
        if let Ok(mut request) = self.submit(Frame::EnvPing {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        }) {
            let answered = matches!(request.recv(DEADLINE).await, Ok(Frame::EnvPong { .. }));
            // A missed diagnostic never revokes or reauthorizes a route.
            self.link.record(started, answered);
        }
    }
}

pub(super) struct Target {
    pub(super) name: String,
    pub(super) active: bool,
    pub(super) client: Option<Arc<Client>>,
    // Derived by the verified share for mobile and owner devices, not from tool input.
    pub(super) session_id: String,
}

impl Target {
    fn same_socket(&self, other: &Self) -> bool {
        self.name == other.name
            && match (&self.client, &other.client) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    async fn sample(&self) -> Option<resources::Resources> {
        let client = self
            .client
            .as_ref()
            .filter(|c| c.online() && c.link.ping.get().is_some())?;
        let snapshot = async {
            let mut request = client
                .submit(Frame::EnvResources {
                    id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                    session_id: self.session_id.clone(),
                })
                .ok()?;
            match request.recv(DEADLINE).await.ok()? {
                Frame::EnvResourcesInfo { resources, .. } => Some(resources),
                _ => None,
            }
        };
        let (_, resources) = tokio::join!(biased; client.ping(), snapshot);
        resources
    }

    fn render(&self, resources: Option<resources::Resources>) -> String {
        let mark = if self.active { " (active)" } else { "" };
        let label = format!("- {}{mark}", self.name);
        let Some(client) = &self.client else {
            return format!("{label}: offline");
        };
        let state = if !client.online() {
            "offline"
        } else if resources.is_none()
            && client.link.recent().back().is_some_and(|s| s.rtt.is_none())
        {
            "connected, last probe missed"
        } else {
            "online"
        };
        let age = client.link.connected.elapsed().as_secs();
        let link = client.link.summary();
        let detail = match resources {
            _ if !client.online() => "Resources unavailable while offline.".into(),
            Some(r) => r.to_string(),
            None if client.link.ping.get().is_none() => "CPU, RAM and disk unavailable. This worker did not offer env.status.v1. Update and reconnect it for full status.".into(),
            None => "CPU, RAM and disk unavailable: no resource reply within 3s.".into(),
        };
        format!("{label}: {state}, last connected {age}s ago\n  {link}\n  {detail}")
    }
}

type Cloud<'a> = (&'a mobile_device::Pool, &'a MobileWorkspace);

fn visible(
    session: &str,
    cloud: Option<Cloud<'_>>,
    name: Option<&str>,
) -> Result<(Vec<Target>, String)> {
    let mut targets = environments::snapshot(session)
        .into_iter()
        .map(|(env, client)| Target {
            name: env.name,
            active: env.active,
            client,
            session_id: session.to_owned(),
        })
        .collect::<Vec<_>>();
    let mut warning = String::new();
    if let Some((devices, workspace)) = cloud {
        anyhow::ensure!(
            session == workspace.session() && mobile_device::authorized(workspace),
            "Cloud authorization expired. Start a new turn."
        );
        let inventory = devices.list(workspace);
        targets.extend(inventory.targets);
        warning = inventory.warning;
    }
    targets.retain(|t| name.is_none_or(|n| t.name == n));
    Ok((targets, warning))
}

pub(crate) async fn environment_status(
    ctx: &ToolContext,
    input: &Value,
    cloud: Option<Cloud<'_>>,
) -> Result<ToolOutput> {
    anyhow::ensure!(
        input
            .as_object()
            .is_some_and(|o| o.iter().all(|(key, value)| match key.as_str() {
                "action" | "intent" | "name" => true,
                "operation" | "timeout_seconds" => value.is_null(),
                _ => false,
            })),
        "status accepts only an optional environment name."
    );
    let name = match &input["name"] {
        Value::Null => None,
        Value::String(s) if !s.trim().is_empty() => Some(s.trim()),
        _ => anyhow::bail!("Use an exact environment name from env action=list."),
    };
    let session = &ctx.session_id;
    let (targets, warning) = visible(session, cloud, name)?;
    if targets.is_empty() {
        // Never sample the gateway, start a worker, or substitute a different
        // device when the requested environment cannot be reached.
        if cloud.is_none()
            && !has_remote_worker(session)
            && name.is_none_or(|n| n == LOCAL_ENV_NAME)
        {
            let resources = resources::snapshot(ctx.working_dir.clone()).await;
            return Ok(ToolOutput::new(format!(
                "- local (active): online\n  Jcode link: local, no remote connection.\n  {resources}"
            )));
        }
        let reason = if name.is_some() {
            "Environment not available. Use env action=list to check names."
        } else {
            "No execution environment is attached. No sandbox was started."
        };
        return Ok(ToolOutput::new(format!("{reason}{warning}")));
    }
    let results = futures::future::join_all(targets.iter().map(Target::sample)).await;
    // Recheck the exact turn, share grant and socket after the bounded wait.
    // Neither a replacement nor a revoked share may supply the old reading.
    let (current, warning) = visible(session, cloud, name)?;
    let rows = targets
        .iter()
        .zip(results)
        .map(
            |(target, result)| match current.iter().find(|c| c.same_socket(target)) {
                Some(found) => found.render(result),
                None => format!(
                    "- {}: connection changed while checking status. Check env action=list.",
                    target.name
                ),
            },
        )
        .collect::<Vec<_>>();
    Ok(ToolOutput::new(format!("{}{warning}", rows.join("\n"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn history_is_bounded_by_count_and_age_and_misses_are_not_zeroes() {
        let link = Link::new();
        for _ in 0..MAX_SAMPLES + 1 {
            link.record(Instant::now(), false);
        }
        assert_eq!(link.recent().len(), MAX_SAMPLES);
        tokio::time::advance(Duration::from_secs(2)).await;
        link.record(Instant::now() - Duration::from_millis(40), true);
        let summary = link.summary();
        assert!(summary.contains("1/64 replies, latest 40.0 ms") && !summary.contains("median"));
        tokio::time::advance(WINDOW).await;
        assert!(link.summary().contains("1/1 replies"));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(link.summary().contains("no recent probe samples"));
    }
}
