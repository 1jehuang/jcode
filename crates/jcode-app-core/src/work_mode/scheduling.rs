use super::*;
use futures::FutureExt;
use tokio::sync::oneshot;

struct Job {
    id: String,
    route: ModelRoute,
    snapshot: Snapshot,
    request: String,
    token_budget: Option<u64>,
}

impl Turn {
    pub(super) fn schedule(self: &Arc<Self>) -> Result<()> {
        if self.config.direct != WorkDirect::Adaptive { return Ok(()); }
        let mut jobs = Vec::new();
        let mut state = self.run.lock();
        let mut slots = self.config.max_workers.saturating_sub(state.tasks.values().filter(|task| task.in_flight).count());
        let mut remaining = self.config.max_worker_tokens.map(|cap| {
            cap.saturating_sub(state.charged_tokens)
                .saturating_sub(state.tasks.values().map(|task| task.reserved).fold(0, u64::saturating_add))
        });
        let mut dirty = false;
        let pending = state.tasks.iter().filter(|(_, task)| matches!(task.status, TaskStatus::Pending | TaskStatus::Ready))
            .map(|(id, _)| id.clone()).collect::<Vec<_>>();
        for id in pending {
            let task = &state.tasks[&id];
            let dependencies = task.contract.dependencies.iter().map(|id| state.tasks.get(id).map(|task| task.status));
            if dependencies.clone().any(|status| matches!(status, None | Some(TaskStatus::Cancelled))) {
                let task = state.tasks.get_mut(&id).expect("task came from map");
                task.status = TaskStatus::Failed;
                task.note = Some("A dependency was cancelled. Complete the dependent work directly.".into());
                dirty = true;
                continue;
            }
            if !dependencies.clone().all(|status| status == Some(TaskStatus::Completed)) { continue; }
            let task = state.tasks.get_mut(&id).expect("task came from map");
            if task.status == TaskStatus::Pending { task.status = TaskStatus::Ready; dirty = true; }
            if slots == 0 { continue; }
            if state.attempts >= self.config.max_worker_turns {
                let task = state.tasks.get_mut(&id).expect("task came from map");
                task.status = TaskStatus::Failed;
                task.note = Some("Worker request budget exhausted; implement directly".into());
                dirty = true;
                continue;
            }
            let task = state.tasks.get_mut(&id).expect("task came from map");
            let budget = match (remaining, task.contract.budget_tokens) {
                (Some(remaining), Some(requested)) => Some(remaining.min(requested)),
                (a, b) => a.or(b),
            };
            if budget == Some(0) && state.tasks.values().any(|task| task.in_flight) { continue; }
            let task = state.tasks.get_mut(&id).expect("task came from map");
            match self.make_job(task, budget) {
                Ok(job) => {
                    task.status = TaskStatus::Running;
                    task.in_flight = true;
                    task.attempts += 1;
                    task.reserved = budget.unwrap_or(0);
                    task.report = None;
                    task.snapshot = None;
                    task.inspected = false;
                    task.note = None;
                    remaining = remaining.map(|left| left.saturating_sub(task.reserved));
                    state.attempts += 1;
                    slots -= 1;
                    jobs.push(job);
                }
                Err(error) => {
                    task.status = TaskStatus::Failed;
                    task.note = Some(format!("Worker admission: {error:#}"));
                }
            }
            dirty = true;
        }
        if !dirty { return Ok(()); }
        // No provider request starts until its admission state is durable.
        if let Err(error) = self.run.save(&state) {
            for job in &jobs {
                let task = state.tasks.get_mut(&job.id).expect("job came from map");
                task.in_flight = false;
                task.reserved = 0;
                task.status = TaskStatus::Failed;
                task.note = Some("Could not persist Worker admission; no request started".into());
            }
            return Err(error);
        }
        // Register cancels before releasing the state mutex. Otherwise a Lead
        // cancel immediately after enqueue could miss the abort signal.
        for job in jobs {
            let (cancel_tx, cancel_rx) = oneshot::channel();
            self.run.jobs.lock().unwrap_or_else(|e| e.into_inner()).insert(job.id.clone(), cancel_tx);
            self.launch(job, cancel_rx);
        }
        drop(state);
        self.publish();
        Ok(())
    }

    fn make_job(&self, task: &Task, token_budget: Option<u64>) -> Result<Job> {
        let route = routing::resolve(&self.routes, &task.route, self.config.billing)?;
        let cwd = self.cwd.as_deref().context("Workers require a project working directory")?;
        let contract = &task.contract;
        let snapshot = Snapshot::capture(cwd, &contract.writable, &contract.readable, &contract.forbidden)?;
        let request = worker::request(contract, &snapshot, task.note.as_deref());
        ensure!(token_budget.is_none_or(|budget| worker::estimated_input_bound(&request) < budget), "Worker token budget is too small for the snapshot; narrow it or implement directly");
        Ok(Job { id: task.contract.id.clone(), route, snapshot, request, token_budget })
    }

    fn launch(self: &Arc<Self>, job: Job, mut cancel: oneshot::Receiver<()>) {
        let run = Arc::clone(&self.run);
        let weak = Arc::downgrade(self);
        let session = self.session.clone();
        let affinity = format!("{}-work-{}-{}", session, job.id, uuid::Uuid::new_v4());
        let template = Arc::clone(&self.template);
        let profile = self.config.profile;
        tokio::spawn(async move {
            let attempt = std::panic::AssertUnwindSafe(async {
                let provider = match routing::isolated_route(template.as_ref(), &job.route, &affinity) {
                    Ok(provider) => provider,
                    Err(error) => return (Err(error), worker::Usage::default()),
                };
                if worker::estimated_input_bound(&job.request).saturating_add(1024) > provider.context_window() as u64 {
                    return (Err(anyhow::anyhow!("Worker context cannot fit this bounded snapshot; narrow the scope or choose a compatible model")), worker::Usage::default());
                }
                if profile == crate::config::WorkProfile::Economy && provider.available_efforts().iter().any(|level| *level == "low") {
                    let _ = provider.set_reasoning_effort("low");
                }
                tokio::select! {
                    result = worker::run(provider.as_ref(), job.request, job.token_budget) => result,
                    _ = &mut cancel => (Err(anyhow::anyhow!("Worker cancelled")), worker::Usage::default()),
                }
            }).catch_unwind().await.unwrap_or_else(|_| (Err(anyhow::anyhow!("Worker provider panicked")), worker::Usage::default()));
            run.record_worker_result(&job.id, &job.route, job.snapshot, attempt);
            // If the Lead is between turns, retain results, but don't start
            // dependent requests without its currently pinned configuration.
            if let Some(turn) = weak.upgrade().or_else(|| active(&session)) {
                if let Err(error) = turn.schedule() { crate::logging::warn(&format!("Work Mode scheduler: {error:#}")); }
                turn.publish();
            }
        });
    }
}

impl Run {
    fn record_worker_result(&self, id: &str, route: &ModelRoute, snapshot: Snapshot, (result, usage): (Result<worker::Report>, worker::Usage)) {
        let mut state = self.lock();
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        let Some(task) = state.tasks.get_mut(id) else { return; };
        let charge = if usage.input.is_some() && usage.output.is_some() { usage.observed_total() } else { task.reserved.max(usage.observed_total()) };
        task.in_flight = false;
        task.reserved = 0;
        task.estimated_cost_micros = route.cheapness.as_ref().and_then(|cost| {
            let input = usage.input?;
            let output = usage.output?;
            let uncached = input.saturating_add(usage.cache_write.unwrap_or(0));
            Some(uncached.saturating_mul(cost.input_price_per_mtok_micros?)
                .saturating_add(output.saturating_mul(cost.output_price_per_mtok_micros?))
                .saturating_add(usage.cache_read.unwrap_or(0).saturating_mul(cost.cache_read_price_per_mtok_micros.or(cost.input_price_per_mtok_micros)?)) / 1_000_000)
        });
        task.usage = usage;
        if task.status != TaskStatus::Cancelled {
            match result {
                Ok(report) if report.status == worker::Completion::Proposed => {
                    match snapshot.propose(&report.edits) {
                        Ok(_) => {
                            task.snapshot = Some(snapshot);
                            task.report = Some(report);
                            task.status = TaskStatus::AwaitingReview;
                        }
                        Err(error) => {
                            task.note = Some(format!("Invalid proposal: {error:#}"));
                            task.status = TaskStatus::Failed;
                        }
                    }
                }
                Ok(report) => {
                    task.note = Some(format!("Worker blocked: {}", report.summary));
                    task.status = TaskStatus::Failed;
                }
                Err(error) => {
                    task.note = Some(format!("Worker failed: {error:#}").chars().take(600).collect());
                    task.status = TaskStatus::Failed;
                }
            }
        }
        state.charged_tokens = state.charged_tokens.saturating_add(charge);
        if let Err(error) = self.save(&state) { crate::logging::warn(&format!("Work Mode Worker result durability: {error:#}")); }
    }
}
