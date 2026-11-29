use super::*;
use futures::FutureExt;
use tokio::sync::oneshot;

const WORKER_QUOTA_SWITCH_AT: f32 = 0.95;

struct Job {
    id: String,
    route: ModelRoute,
    provider: Arc<dyn Provider>,
    snapshot: Snapshot,
    request: String,
    token_budget: Option<u64>,
    quota_switch: Option<String>,
}

pub(super) fn is_limit_error(error: &str) -> bool {
    quota::classify_error(error).is_some()
}

pub(super) fn handoff_to_lead(state: &mut State, id: &str, reason: String) {
    let Some(task) = state.tasks.get_mut(id) else {
        return;
    };
    let objective = task.contract.objective.clone();
    let task_id = task.contract.id.clone();
    task.status = TaskStatus::HandedToLead;
    task.snapshot = None;
    task.report = None;
    task.inspected = false;
    task.inspected_in_message = None;
    task.recovery_strategy = Some("lead_takeover".into());
    task.note = Some(reason.clone());
    if !state.handoffs.iter().any(|existing| existing == &task_id) {
        state.handoffs.push(task_id.clone());
    }
    state.fallback_events.push(format!("Task '{task_id}' handed to Lead: {reason}"));
    let lead_item = format!("Complete handed-off task '{task_id}': {objective}");
    if !state.lead_tasks.iter().any(|existing| existing == &lead_item) && state.lead_tasks.len() < MAX_TASKS {
        state.lead_tasks.push(lead_item);
    }
    state.invalidate_gates();
}

fn build_handoff_context(
    state: &State,
    task: &Task,
    previous_route: &str,
    error: Option<&str>,
    partial_report: Option<&worker::Report>,
    partial_proposal: Option<&proposal::Proposal>,
) -> worker::HandoffContext {
    let mut ctx = task.handoff.clone().unwrap_or_default();
    ctx.previous_route = Some(previous_route.to_string());
    if let Some(report) = partial_report {
        if !report.summary.trim().is_empty() {
            ctx.completed_summary = Some(report.summary.clone());
        }
        if !report.edits.is_empty() {
            ctx.partial_edits = report.edits.clone();
        }
        if !report.unresolved.is_empty() {
            ctx.remaining_work = report.unresolved.clone();
        }
    }
    if let Some(proposal) = partial_proposal {
        ctx.modified_files = proposal.modified_files().to_vec();
    }
    if ctx.remaining_work.is_empty() {
        ctx.remaining_work.push(task.contract.deliverables.clone());
    }
    if let Some(err) = error {
        let bounded: String = err.chars().take(240).collect();
        if !ctx.unresolved_errors.iter().any(|existing| existing == &bounded) {
            ctx.unresolved_errors.push(bounded);
        }
        if ctx.unresolved_errors.len() > 6 {
            let drain = ctx.unresolved_errors.len() - 6;
            ctx.unresolved_errors.drain(0..drain);
        }
    }
    ctx.commands_executed = state.gates.values().map(|g| g.command.clone()).collect();
    ctx.test_results = state
        .gates
        .iter()
        .filter_map(|(id, g)| {
            g.exit.map(|code| format!("{id} ({}): exit {code}", g.command))
        })
        .collect();
    for ev in &task.contract.librarycu_evidence {
        if !ctx.librarycu_evidence.iter().any(|existing| existing == ev) {
            ctx.librarycu_evidence.push(ev.clone());
        }
    }
    ctx
}

impl Turn {
    pub(super) fn schedule(self: &Arc<Self>) -> Result<()> {
        if self.config.direct != WorkDirect::Adaptive { return Ok(()); }
        let mut jobs = Vec::new();
        let mut state = self.run.lock();
        if state.blocked { return Ok(()); }
        let mut slots = self.config.max_workers.saturating_sub(state.tasks.values().filter(|task| task.in_flight).count());
        let mut remaining = self.config.max_worker_tokens.map(|cap| {
            cap.saturating_sub(state.charged_tokens)
                .saturating_sub(state.tasks.values().map(|task| task.reserved).fold(0, u64::saturating_add))
        });
        let mut dirty = false;
        let pending = state.tasks.iter().filter(|(_, task)| matches!(task.status, TaskStatus::Pending | TaskStatus::Ready))
            .map(|(id, _)| id.clone()).collect::<Vec<_>>();
        for id in pending {
            let dependencies = state.tasks[&id]
                .contract
                .dependencies
                .iter()
                .map(|dep| state.tasks.get(dep).map(|task| task.status))
                .collect::<Vec<_>>();
            if dependencies.iter().any(|status| matches!(status, None | Some(TaskStatus::Cancelled))) {
                let task = state.tasks.get_mut(&id).expect("task came from map");
                task.status = TaskStatus::Failed;
                task.note = Some("A dependency was cancelled. Complete the dependent work directly.".into());
                dirty = true;
                continue;
            }
            if !dependencies.iter().all(|status| matches!(status, Some(TaskStatus::Completed | TaskStatus::HandedToLead))) { continue; }
            if state.tasks[&id].status == TaskStatus::Pending {
                state.tasks.get_mut(&id).expect("task came from map").status = TaskStatus::Ready;
                dirty = true;
            }
            if slots == 0 { continue; }
            if state.attempts >= self.config.max_worker_turns {
                handoff_to_lead(&mut state, &id, "Worker request budget exhausted; handed to Lead for direct implementation".into());
                let now = quota::now_unix_secs();
                self.reconcile_auto_checkpoint(&mut state, None, auto::AutoCheckpoint::QuotaExhaustion, now);
                dirty = true;
                continue;
            }
            let budget = {
                let task = &state.tasks[&id];
                match (remaining, task.contract.budget_tokens) {
                    (Some(remaining), Some(requested)) => Some(remaining.min(requested)),
                    (a, b) => a.or(b),
                }
            };
            if budget == Some(0) && state.tasks.values().any(|task| task.in_flight) { continue; }
            match self.make_job(&state, &state.tasks[&id], budget) {
                Ok(job) => {
                    let selected_route = routing::selector(&job.route);
                    let current_route = state.tasks[&id].route.clone();
                    if current_route != selected_route {
                        state.escalations += 1;
                    }
                    if let Some(reason) = &job.quota_switch {
                        state.fallback_events.push(format!(
                            "Task '{id}': {current_route} -> {selected_route} ({reason})"
                        ));
                    }
                    let task = state.tasks.get_mut(&id).expect("task came from map");
                    if task.route != selected_route {
                        task.reassigned_from = Some(task.route.clone());
                        task.route = selected_route;
                    }
                    task.status = TaskStatus::Running;
                    task.in_flight = true;
                    task.attempts += 1;
                    task.last_attempt_route = Some(task.route.clone());
                    task.reserved = budget.unwrap_or(0);
                    task.started_at = Some(std::time::Instant::now());
                    task.elapsed_secs_last = None;
                    task.live_progress = None;
                    task.context_window = Some(job.provider.context_window());
                    task.report = None;
                    task.snapshot = None;
                    task.inspected = false;
                    task.inspected_in_message = None;
                    task.note = None;
                    let reserved = task.reserved;
                    remaining = remaining.map(|left| left.saturating_sub(reserved));
                    state.attempts += 1;
                    slots -= 1;
                    jobs.push(job);
                }
                Err(error) => {
                    let err_str = format!("{error:#}");
                    let now = quota::now_unix_secs();
                    let wait_secs = quota::soonest_recoverable_cooldown_secs(&state, &self.routes, now);
                    if let Some(secs) = wait_secs
                        && state.tasks[&id].retry_count < self.config.retries.max(1)
                    {
                        let task = state.tasks.get_mut(&id).expect("task came from map");
                        task.status = TaskStatus::Pending;
                        task.retry_count += 1;
                        task.recovery_strategy = Some(format!("cooldown_wait_{secs}s"));
                        task.note = Some(format!("Waiting {secs}s for rate-limit cooldown"));
                        state.retry_count += 1;
                        self.schedule_cooldown_wake(secs);
                    } else if is_limit_error(&err_str) || !state.limited_routes.is_empty() || !state.shared_quotas.is_empty() {
                        handoff_to_lead(&mut state, &id, format!("No non-limited compatible Worker route available ({err_str}); handed to Lead"));
                        self.reconcile_auto_checkpoint(&mut state, None, auto::AutoCheckpoint::QuotaExhaustion, now);
                    } else {
                        let task = state.tasks.get_mut(&id).expect("task came from map");
                        task.status = TaskStatus::Failed;
                        task.note = Some(format!("Worker admission: {err_str}"));
                        self.reconcile_auto_checkpoint(&mut state, None, auto::AutoCheckpoint::WorkerFailure, now);
                    }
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

    fn schedule_cooldown_wake(self: &Arc<Self>, secs: u64) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(secs.clamp(1, quota::SHORT_COOLDOWN_FALLBACK_SECS))).await;
            if let Some(turn) = weak.upgrade() {
                let _ = turn.schedule();
                turn.publish();
            }
        });
    }

    fn make_job(
        &self,
        state: &State,
        task: &Task,
        token_budget: Option<u64>,
    ) -> Result<Job> {
        let cwd = self.cwd.as_deref().context("Workers require a project working directory")?;
        let contract = &task.contract;
        let snapshot = Snapshot::capture(cwd, &contract.writable, &contract.readable, &contract.forbidden)?;
        let request = worker::request(contract, &snapshot, task.note.as_deref(), task.handoff.as_ref());
        let input_bound = worker::estimated_input_bound(&request);
        ensure!(token_budget.is_none_or(|budget| input_bound < budget), "Worker token budget is too small for the snapshot; narrow it or implement directly");

        let now = quota::now_unix_secs();
        let primary = routing::catalog_route(&self.routes, &task.route)
            .context("Previous Worker route is missing from the catalog")?;
        let primary_pressure = quota::worker_quota_utilization(primary);
        let near_limit = primary_pressure.is_some_and(|used| used > WORKER_QUOTA_SWITCH_AT);
        let exhausted = primary_pressure == Some(1.0);
        let primary_group = quota::shared_quota_group(primary);
        let mut candidates = Vec::new();
        let mut other_substitutes = Vec::new();
        for candidate in routing::fallback_worker_candidates(
            &self.config,
            &self.routes,
            &self.lead,
            state,
            &task.tried_routes,
            contract.complexity,
            Some(input_bound),
        ) {
            if routing::selector(&candidate) == task.route
                || !routing::preserves_worker_quality(&self.config, primary, &candidate)
            {
                continue;
            }
            let pressure = quota::worker_quota_utilization(&candidate);
            if pressure.is_some_and(|used| used > WORKER_QUOTA_SWITCH_AT) {
                continue;
            }
            if near_limit && pressure.is_some() && quota::shared_quota_group(&candidate) != primary_group {
                candidates.push(candidate);
            } else {
                other_substitutes.push(candidate);
            }
        }
        candidates.sort_by_key(|candidate| candidate.model != primary.model);
        other_substitutes.sort_by_key(|candidate| candidate.model != primary.model);
        if !exhausted
            && routing::check(primary, self.config.billing).is_ok()
            && quota::is_route_blocked(state, primary, now).is_none()
        {
            candidates.push(primary.clone());
        }
        candidates.extend(other_substitutes);
        if candidates.is_empty() && exhausted {
            bail!("Worker quota exceeded on the selected route and no quality-preserving replacement is available");
        }
        ensure!(!candidates.is_empty(), "No eligible non-limited Worker route preserves the selected model's quality");

        let mut last_error = None;
        for route in candidates {
            let affinity = format!("{}-work-{}-{}", self.session, contract.id, uuid::Uuid::new_v4());
            match routing::isolated_route(self.template.as_ref(), &route, &affinity) {
                Ok(provider) => {
                    if input_bound.saturating_add(1024) > provider.context_window() as u64 {
                        last_error = Some(anyhow::anyhow!(
                            "context window on {} cannot fit this bounded snapshot",
                            routing::selector(&route)
                        ));
                        continue;
                    }
                    let quota_switch = primary_pressure
                        .filter(|used| *used > WORKER_QUOTA_SWITCH_AT && routing::selector(&route) != task.route)
                        .map(|used| format!("measured quota remaining {:.1}%", (1.0 - used) * 100.0));
                    return Ok(Job {
                        id: contract.id.clone(),
                        route,
                        provider,
                        snapshot,
                        request,
                        token_budget,
                        quota_switch,
                    });
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("No compatible Worker route could be initialized")))
    }

    fn launch(self: &Arc<Self>, job: Job, mut cancel: oneshot::Receiver<()>) {
        let run = Arc::clone(&self.run);
        let weak = Arc::downgrade(self);
        let session = self.session.clone();
        let profile = self.config.profile;
        let id = job.id.clone();
        let route = job.route.clone();
        let provider = job.provider;
        let snapshot = job.snapshot;
        let request = job.request;
        let token_budget = job.token_budget;
        let context_window = provider.context_window();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let weak_progress = weak.clone();
            let id_progress = id.clone();
            let attempt = std::panic::AssertUnwindSafe(async {
                if profile == crate::config::WorkProfile::Economy
                    && provider.available_efforts().iter().any(|level| *level == "low")
                {
                    let _ = provider.set_reasoning_effort("low");
                }
                tokio::select! {
                    result = worker::run(provider.as_ref(), &snapshot, request, token_budget, |progress| {
                        if let Some(turn) = weak_progress.upgrade() {
                            turn.update_worker_progress(&id_progress, progress);
                        }
                    }) => result,
                    _ = &mut cancel => (Err(anyhow::anyhow!("Worker cancelled")), worker::Usage::default()),
                }
            }).catch_unwind().await.unwrap_or_else(|_| (Err(anyhow::anyhow!("Worker provider panicked")), worker::Usage::default()));
            let latency_ms = started.elapsed().as_millis() as u64;
            if let Some(turn) = weak.upgrade().or_else(|| active(&session)) {
                turn.finish_worker_attempt(&id, &route, snapshot, attempt, latency_ms, context_window);
            } else {
                run.record_worker_result_detached(&id, &route, snapshot, attempt, latency_ms, context_window);
            }
        });
    }

    pub(super) fn finish_worker_attempt(
        self: &Arc<Self>,
        id: &str,
        route: &ModelRoute,
        snapshot: Snapshot,
        (result, usage): (Result<worker::Report>, worker::Usage),
        latency_ms: u64,
        context_window: usize,
    ) {
        let mut should_schedule = false;
        let mut cooldown_wait_secs: Option<u64> = None;
        {
            let now = quota::now_unix_secs();
            let mut state = self.run.lock();
            self.run.jobs.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
            if !state.tasks.contains_key(id) { return; }
            let charge = {
                let task = state.tasks.get_mut(id).expect("task exists");
                charge_worker_usage(task, route, &usage)
            };
            let is_cancelled = state.tasks[id].status == TaskStatus::Cancelled;
            if !is_cancelled {
                match result {
                    Ok(report) if report.status == worker::Completion::Proposed => {
                        let task = state.tasks.get_mut(id).expect("task exists");
                        let applied = apply_proposed_report(task, snapshot, report);
                        if applied {
                            quota::record_success(&mut state, route, latency_ms, context_window, now);
                        }
                    }
                    Ok(report) => {
                        let failed_sel = routing::selector(route);
                        let partial_prop = snapshot.propose(&report.edits).ok();
                        let handoff_ctx = build_handoff_context(
                            &state,
                            &state.tasks[id],
                            &failed_sel,
                            Some(&report.summary),
                            Some(&report),
                            partial_prop.as_ref(),
                        );
                        let task = state.tasks.get_mut(id).expect("task exists");
                        task.handoff = Some(handoff_ctx);
                        task.note = Some(format!("Worker blocked: {}", report.summary));
                        task.status = TaskStatus::Failed;
                        self.reconcile_auto_checkpoint(&mut state, None, auto::AutoCheckpoint::WorkerFailure, now);
                    }
                    Err(error) => {
                        let err_text = format!("{error:#}");
                        let failed_sel = routing::selector(route);
                        if let Some(classification) = quota::record_limit(&mut state, route, &err_text, now) {
                            let handoff_start = std::time::Instant::now();
                            let handoff_ctx = build_handoff_context(
                                &state,
                                &state.tasks[id],
                                &failed_sel,
                                Some(&classification.summary),
                                None,
                                None,
                            );
                            let overhead_tokens = serde_json::to_string(&handoff_ctx)
                                .map_or(0, |s| (s.len() / 4) as u64);
                            {
                                let task = state.tasks.get_mut(id).expect("task exists");
                                if !task.tried_routes.iter().any(|tried| tried == &failed_sel) {
                                    task.tried_routes.push(failed_sel.clone());
                                }
                                task.handoff = Some(handoff_ctx);
                            }

                            let task_ref = &state.tasks[id];
                            let prefer_lead = (task_ref.contract.complexity >= 3 && task_ref.attempts >= 2)
                                || task_ref.handoff_count >= self.config.max_handoffs
                                || state.handoff_count >= self.config.max_handoffs.saturating_mul(2)
                                || state.attempts >= self.config.max_worker_turns
                                || self.config.max_worker_tokens.is_some_and(|cap| state.charged_tokens.saturating_add(charge) >= cap);

                            let min_ctx = if classification.kind == quota::LimitKind::ContextWindow {
                                Some((context_window as u64).saturating_add(1))
                            } else {
                                None
                            };
                            let next_candidate = if !prefer_lead {
                                routing::fallback_worker_candidates(
                                    &self.config,
                                    &self.routes,
                                    &self.lead,
                                    &state,
                                    &task_ref.tried_routes,
                                    task_ref.contract.complexity,
                                    min_ctx,
                                )
                                .into_iter()
                                .filter(|candidate| {
                                    routing::preserves_worker_quality(&self.config, route, candidate)
                                        && quota::worker_quota_utilization(candidate).is_none_or(|used| used <= WORKER_QUOTA_SWITCH_AT)
                                })
                                .min_by_key(|candidate| candidate.model != route.model)
                            } else {
                                None
                            };

                            if let Some(next_route) = next_candidate {
                                let next_sel = routing::selector(&next_route);
                                let task = state.tasks.get_mut(id).expect("task exists");
                                task.reassigned_from = Some(failed_sel.clone());
                                task.route = next_sel.clone();
                                task.status = TaskStatus::Pending;
                                task.limit_hops += 1;
                                task.handoff_count += 1;
                                task.recovery_strategy = Some(format!("worker_failover:{}", classification.kind.label()));
                                task.note = Some(format!(
                                    "{} on {failed_sel}; reassigned to {next_sel} with preserved progress",
                                    classification.kind.label()
                                ));
                                state.handoff_count += 1;
                                state.escalations += 1;
                                state.total_handoff_overhead_tokens = state.total_handoff_overhead_tokens.saturating_add(overhead_tokens);
                                state.total_handoff_overhead_ms = state.total_handoff_overhead_ms.saturating_add(handoff_start.elapsed().as_millis() as u64);
                                state.fallback_events.push(format!("Task '{id}': {failed_sel} ({}) -> {next_sel}", classification.kind.label()));
                                should_schedule = true;
                            } else if classification.recoverable_via_wait
                                && !classification.definitive_exhaustion
                                && task_ref.retry_count < self.config.retries.max(1)
                                && state.attempts < self.config.max_worker_turns
                                && let Some(wait_secs) = classification.retry_after_secs.filter(|s| *s <= quota::SHORT_COOLDOWN_FALLBACK_SECS)
                            {
                                let task = state.tasks.get_mut(id).expect("task exists");
                                task.status = TaskStatus::Pending;
                                task.retry_count += 1;
                                task.recovery_strategy = Some(format!("cooldown_wait_{wait_secs}s"));
                                task.note = Some(format!("Recoverable {} on {failed_sel}; waiting {wait_secs}s", classification.kind.label()));
                                state.retry_count += 1;
                                state.fallback_events.push(format!("Task '{id}': waiting {wait_secs}s cooldown on {failed_sel}"));
                                cooldown_wait_secs = Some(wait_secs);
                            } else {
                                let split_hint = if classification.kind == quota::LimitKind::ContextWindow {
                                    " (context-window limit; consider splitting into smaller file scopes)"
                                } else {
                                    ""
                                };
                                let tried = state.tasks[id].tried_routes.join(", ");
                                handoff_to_lead(
                                    &mut state,
                                    id,
                                    format!(
                                        "Worker hit {} on [{tried}]{split_hint}; no eligible quality-preserving retry remained, handed to Lead ({})",
                                        classification.kind.label(),
                                        classification.summary
                                    ),
                                );
                                state.total_handoff_overhead_tokens = state.total_handoff_overhead_tokens.saturating_add(overhead_tokens);
                                self.reconcile_auto_checkpoint(&mut state, None, auto::AutoCheckpoint::QuotaExhaustion, now);
                            }
                        } else {
                            let handoff_ctx = build_handoff_context(&state, &state.tasks[id], &failed_sel, Some(&err_text), None, None);
                            let task = state.tasks.get_mut(id).expect("task exists");
                            task.handoff = Some(handoff_ctx);
                            task.note = Some(format!("Worker failed: {err_text}").chars().take(600).collect());
                            task.status = TaskStatus::Failed;
                            self.reconcile_auto_checkpoint(&mut state, None, auto::AutoCheckpoint::WorkerFailure, now);
                        }
                    }
                }
            }
            state.charged_tokens = state.charged_tokens.saturating_add(charge);
            if let Err(error) = self.run.save(&state) {
                crate::logging::warn(&format!("Work Mode Worker result durability: {error:#}"));
            }
        }
        if let Some(secs) = cooldown_wait_secs {
            self.schedule_cooldown_wake(secs);
        } else if should_schedule || self.run.lock().tasks.values().any(|t| matches!(t.status, TaskStatus::Pending | TaskStatus::Ready)) {
            if let Err(error) = self.schedule() {
                crate::logging::warn(&format!("Work Mode scheduler: {error:#}"));
            }
        }
        self.publish();
    }
}

fn charge_worker_usage(task: &mut Task, route: &ModelRoute, usage: &worker::Usage) -> u64 {
    let charge = if usage.input.is_some() && usage.output.is_some() {
        usage.observed_total()
    } else {
        task.reserved.max(usage.observed_total())
    };
    task.in_flight = false;
    task.reserved = 0;
    task.elapsed_secs_last = task.started_at.map(|s| s.elapsed().as_secs());
    task.started_at = None;
    task.live_progress = None;
    task.estimated_cost_micros = route.cheapness.as_ref().and_then(|cost| {
        let input = usage.input?;
        let output = usage.output?;
        let uncached = input.saturating_add(usage.cache_write.unwrap_or(0));
        Some(uncached.saturating_mul(cost.input_price_per_mtok_micros?)
            .saturating_add(output.saturating_mul(cost.output_price_per_mtok_micros?))
            .saturating_add(usage.cache_read.unwrap_or(0).saturating_mul(cost.cache_read_price_per_mtok_micros.or(cost.input_price_per_mtok_micros)?)) / 1_000_000)
    });
    task.usage = usage.clone();
    charge
}

fn apply_proposed_report(task: &mut Task, snapshot: Snapshot, report: worker::Report) -> bool {
    match snapshot.propose(&report.edits) {
        Ok(_) => {
            task.snapshot = Some(snapshot);
            task.report = Some(report);
            task.status = TaskStatus::AwaitingReview;
            true
        }
        Err(error) => {
            task.note = Some(format!("Invalid proposal: {error:#}"));
            task.status = TaskStatus::Failed;
            false
        }
    }
}

impl Run {
    fn record_worker_result_detached(
        &self,
        id: &str,
        route: &ModelRoute,
        snapshot: Snapshot,
        (result, usage): (Result<worker::Report>, worker::Usage),
        latency_ms: u64,
        context_window: usize,
    ) {
        let now = quota::now_unix_secs();
        let mut state = self.lock();
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        if !state.tasks.contains_key(id) { return; }
        let charge = {
            let task = state.tasks.get_mut(id).expect("task exists");
            charge_worker_usage(task, route, &usage)
        };
        if state.tasks[id].status != TaskStatus::Cancelled {
            match result {
                Ok(report) if report.status == worker::Completion::Proposed => {
                    let task = state.tasks.get_mut(id).expect("task exists");
                    if apply_proposed_report(task, snapshot, report) {
                        quota::record_success(&mut state, route, latency_ms, context_window, now);
                    }
                }
                Ok(report) => {
                    let task = state.tasks.get_mut(id).expect("task exists");
                    task.note = Some(format!("Worker blocked: {}", report.summary));
                    task.status = TaskStatus::Failed;
                }
                Err(error) => {
                    let err_text = format!("{error:#}");
                    let failed_sel = routing::selector(route);
                    if let Some(classification) = quota::record_limit(&mut state, route, &err_text, now) {
                        let handoff_ctx = build_handoff_context(&state, &state.tasks[id], &failed_sel, Some(&classification.summary), None, None);
                        let task = state.tasks.get_mut(id).expect("task exists");
                        if !task.tried_routes.iter().any(|tried| tried == &failed_sel) {
                            task.tried_routes.push(failed_sel.clone());
                        }
                        task.handoff = Some(handoff_ctx);
                        handoff_to_lead(&mut state, id, format!("Worker hit {} on {failed_sel}; handed to Lead", classification.kind.label()));
                    } else {
                        let task = state.tasks.get_mut(id).expect("task exists");
                        task.note = Some(format!("Worker failed: {err_text}").chars().take(600).collect());
                        task.status = TaskStatus::Failed;
                    }
                }
            }
        }
        state.charged_tokens = state.charged_tokens.saturating_add(charge);
        if let Err(error) = self.save(&state) { crate::logging::warn(&format!("Work Mode Worker result durability: {error:#}")); }
    }
}
